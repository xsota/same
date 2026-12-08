//! Grok Build (`grok agent stdio`) specifics, kept apart from the generic ACP
//! path. Everything here goes through the official `grok` CLI:
//!
//! - Auth: SAME never reads `~/.grok/auth.json`. After `initialize`, the
//!   agent names the credential it found (`_meta.defaultAuthMethodId`:
//!   `cached_token` from `grok login`, or `xai.api_key` from `XAI_API_KEY` /
//!   config.toml); SAME passes that id back to `authenticate` so the agent
//!   loads it. The interactive `grok.com` / `oidc` methods are never chosen.
//! - Session `_meta`: per-session plugin directories (SAME's staged skills),
//!   and `askUserQuestion: false`, since SAME does not answer Grok's
//!   `x.ai/ask_user_question` reverse request.
//! - Quota: the agent's own `x.ai/billing` extension, which the CLI answers
//!   with its stored login. Anything it cannot answer is `Unavailable`.
//! - Token history: `$GROK_HOME/sessions/<cwd>/<session>/usage.json`, which
//!   the CLI writes per turn (see `crate::stats`).

use crate::provider_updates::spec::normalized_command_name;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use same_acp::client::{AcpClient, AcpClientConfig};
use same_acp::exec::ExecTarget;
use same_core::{
    ProviderConfig, ProviderKind, QuotaReport, QuotaSnapshot, QuotaWindow, QuotaWindowKind,
};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;

/// The CLI's executable name.
pub(crate) const COMMAND: &str = "grok";

/// Auth methods that load existing credentials without user interaction.
const NON_INTERACTIVE_AUTH_METHODS: &[&str] = &["cached_token", "xai.api_key"];

const SEVEN_DAYS: u32 = 7 * 24 * 60;
const BILLING_TIMEOUT: Duration = Duration::from_secs(8);

/// Whether `provider` runs the Grok Build CLI over ACP.
pub fn is_grok(provider: &ProviderConfig) -> bool {
    provider.kind == ProviderKind::Acp && normalized_command_name(&provider.command) == COMMAND
}

/// Auth method ids SAME may pass to `authenticate` for this provider.
pub(crate) fn auth_methods(provider: &ProviderConfig) -> Vec<String> {
    if is_grok(provider) {
        NON_INTERACTIVE_AUTH_METHODS
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        Vec::new()
    }
}

/// Staged skills need the native shell route. The shared leader can ignore
/// skills in pluginDirs and ignores changes to those directories on load.
pub(crate) fn use_dedicated_agent(args: &mut Vec<String>) -> Result<()> {
    let agent = args
        .iter()
        .position(|arg| arg == "agent")
        .ok_or_else(|| anyhow!("Grok skill delivery requires the `grok agent stdio` command"))?;
    if let Some(leader) = args[agent + 1..].iter().position(|arg| arg == "--leader") {
        args[agent + 1 + leader] = "--no-leader".into();
    } else if !args[agent + 1..].iter().any(|arg| arg == "--no-leader") {
        args.insert(agent + 1, "--no-leader".into());
    }
    Ok(())
}

/// `_meta` for `session/new` / `session/load`. `plugin_dirs` are absolute
/// paths as the agent sees them.
pub(crate) fn session_meta(
    provider: &ProviderConfig,
    plugin_dirs: &[String],
) -> Option<Map<String, Value>> {
    if !is_grok(provider) {
        return None;
    }
    let mut meta = Map::new();
    meta.insert("askUserQuestion".to_string(), json!(false));
    if !plugin_dirs.is_empty() {
        meta.insert("pluginDirs".to_string(), json!(plugin_dirs));
    }
    Some(meta)
}

pub(crate) fn extension_approval(
    method: &str,
    params: &Value,
) -> Option<same_acp::client::ExtensionApproval> {
    if method != "_x.ai/exit_plan_mode" {
        return None;
    }
    Some(same_acp::client::ExtensionApproval {
        permission_params: json!({
            "sessionId": params["sessionId"],
            "toolCall": {
                "toolCallId": params["toolCallId"],
                "title": "Grok Build: Approve plan",
                "rawInput": params["planContent"],
            },
            "options": [
                { "optionId": "approved", "name": "Approve plan", "kind": "allow_once" },
                { "optionId": "cancelled", "name": "Continue planning", "kind": "reject_once" }
            ]
        }),
        response: |selected| {
            json!({
                "outcome": if selected == Some("approved") { "approved" } else { "cancelled" }
            })
        },
    })
}

pub(crate) async fn check_auth_status(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> crate::manager::ProviderAuthStatus {
    use crate::manager::ProviderAuthStatus;

    let config = crate::acp_profile::client_config(provider, cwd, target, false);
    match AcpClient::spawn_no_tools_with_timeout(config, BILLING_TIMEOUT).await {
        Ok((client, _events)) => {
            let authenticated = client.authenticated_with.is_some();
            let advertises_login = !client.init_result.auth_methods.is_empty();
            client.shutdown().await;
            match (authenticated, advertises_login) {
                (true, _) => ProviderAuthStatus::LoggedIn,
                (false, true) => ProviderAuthStatus::NotLoggedIn,
                _ => ProviderAuthStatus::Unknown,
            }
        }
        Err(_) => ProviderAuthStatus::Unknown,
    }
}

pub(crate) fn windows_install_path(provider: &ProviderConfig) -> Option<std::path::PathBuf> {
    let bin_dir = provider
        .env
        .get("GROK_BIN_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("GROK_BIN_DIR").map(Into::into))
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|home| std::path::PathBuf::from(home).join(".grok").join("bin"))
        })?;
    Some(bin_dir.join("grok.exe"))
}

/// Asks the Grok agent for the account's credit usage (`x.ai/billing`).
pub(crate) async fn fetch_quota(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Result<QuotaReport> {
    let config: AcpClientConfig = crate::acp_profile::client_config(provider, cwd, target, false);
    let (client, _rx) =
        match AcpClient::spawn_no_tools_with_timeout(config, Duration::from_secs(8)).await {
            Ok(connection) => connection,
            Err(err) => {
                return Ok(QuotaReport::Unavailable(format!(
                    "Grok ACP unavailable: {err:#}"
                )))
            }
        };
    if client.authenticated_with.as_deref() == Some("xai.api_key") {
        client.shutdown().await;
        return Ok(QuotaReport::Unavailable(
            "Grok API-key logins do not have plan quotas".to_string(),
        ));
    }
    if client.authenticated_with.is_none() {
        client.shutdown().await;
        return Ok(QuotaReport::Unavailable(
            "Not signed in to Grok; run `grok login`".to_string(),
        ));
    }
    let res = tokio::time::timeout(
        BILLING_TIMEOUT,
        client.ext_request("x.ai/billing", json!({})),
    )
    .await
    .unwrap_or_else(|_| Err(anyhow!("timed out")));
    client.shutdown().await;
    Ok(match res {
        Ok(val) => parse_billing(&val, Utc::now()),
        Err(err) => QuotaReport::Unavailable(format!("Grok did not report its usage: {err:#}")),
    })
}

/// Maps an `x.ai/billing` result to a quota. Only the included-credit usage
/// of the current period is reported; nothing is derived from dollar amounts
/// unless the CLI's older shape is all that is present.
pub(crate) fn parse_billing(val: &Value, now: DateTime<Utc>) -> QuotaReport {
    // Some transports wrap the payload as `{ "result": ... }`.
    let val = val.get("result").unwrap_or(val);
    let Some(config) = val.get("config").filter(|c| c.is_object()) else {
        return QuotaReport::Unavailable("Grok returned no credit usage".to_string());
    };
    let cents = |key: &str| {
        let cents = config.get(key)?.as_object()?;
        match cents.get("val") {
            Some(value) => value.as_f64(),
            None => Some(0.0), // Proto JSON can omit a zero-valued scalar.
        }
    };
    let used_percent = config
        .get("creditUsagePercent")
        .and_then(Value::as_f64)
        .or_else(|| match (cents("used"), cents("monthlyLimit")) {
            (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
            _ => None,
        });
    let Some(used_percent) = used_percent.filter(|p| p.is_finite()) else {
        return QuotaReport::Unavailable("Grok returned no credit usage".to_string());
    };

    let period = config.get("currentPeriod");
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let start = text(period.and_then(|p| p.get("start")))
        .or_else(|| text(config.get("billingPeriodStart")))
        .and_then(|s| parse_time(&s));
    let end = text(period.and_then(|p| p.get("end")))
        .or_else(|| text(config.get("billingPeriodEnd")))
        .and_then(|s| parse_time(&s));
    let weekly = text(period.and_then(|p| p.get("type")))
        .is_some_and(|t| t.to_ascii_uppercase().contains("WEEK"));
    let minutes = if weekly {
        SEVEN_DAYS
    } else {
        match (start, end) {
            (Some(s), Some(e)) if e > s => u32::try_from((e - s).num_minutes()).unwrap_or(0),
            _ => 0,
        }
    };
    let plan = val
        .get("subscription_tier")
        .or_else(|| val.get("subscriptionTier"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    QuotaReport::Available(QuotaSnapshot {
        plan,
        windows: vec![QuotaWindow {
            kind: QuotaWindowKind::Rolling { minutes },
            used_percent: used_percent.clamp(0.0, 100.0),
            resets_at: end,
        }],
        fetched_at: now,
    })
}

fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn provider(command: &str, kind: ProviderKind) -> ProviderConfig {
        ProviderConfig {
            id: "x".into(),
            name: "x".into(),
            kind,
            enabled: true,
            command: command.into(),
            args: vec![],
            env: Default::default(),
            wsl: None,
            default_model: None,
            default_effort: None,
            models: vec![],
            description: String::new(),
        }
    }

    #[test]
    fn staged_skills_use_a_dedicated_agent_even_if_leader_was_requested() {
        for initial in [
            vec!["--no-auto-update", "agent", "stdio"],
            vec!["--no-auto-update", "agent", "--leader", "stdio"],
            vec!["--no-auto-update", "agent", "--no-leader", "stdio"],
        ] {
            let mut args = initial.into_iter().map(str::to_string).collect();
            use_dedicated_agent(&mut args).unwrap();
            assert_eq!(args, ["--no-auto-update", "agent", "--no-leader", "stdio"]);
        }
    }

    #[test]
    fn detects_grok_by_command_only() {
        assert!(is_grok(&provider("grok", ProviderKind::Acp)));
        assert!(is_grok(&provider(
            "/home/u/.grok/bin/grok",
            ProviderKind::Acp
        )));
        assert!(is_grok(&provider(
            r"C:\Users\u\.grok\bin\grok.exe",
            ProviderKind::Acp
        )));
        assert!(!is_grok(&provider("opencode", ProviderKind::Acp)));
        assert!(!is_grok(&provider("agy", ProviderKind::Acp)));
        assert!(!is_grok(&provider("grok", ProviderKind::ClaudeCli)));
    }

    #[test]
    fn profile_is_empty_for_other_acp_agents() {
        let other = provider("opencode", ProviderKind::Acp);
        assert!(auth_methods(&other).is_empty());
        assert!(session_meta(&other, &["/x".into()]).is_none());

        let grok = provider("grok", ProviderKind::Acp);
        assert_eq!(auth_methods(&grok), ["cached_token", "xai.api_key"]);
        let meta = session_meta(&grok, &[]).unwrap();
        assert_eq!(meta.get("askUserQuestion"), Some(&json!(false)));
        assert!(meta.get("pluginDirs").is_none());
        let meta = session_meta(&grok, &["/s/plugin".into()]).unwrap();
        assert_eq!(meta.get("pluginDirs"), Some(&json!(["/s/plugin"])));
    }

    #[test]
    fn parses_weekly_credit_usage() {
        let now = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
        let report = parse_billing(
            &json!({
                "config": {
                    "creditUsagePercent": 42.5,
                    "currentPeriod": {
                        "type": "USAGE_PERIOD_TYPE_WEEKLY",
                        "start": "2026-12-01T00:00:00Z",
                        "end": "2026-12-08T00:00:00Z"
                    }
                },
                "subscription_tier": "SuperGrok Heavy"
            }),
            now,
        );
        let QuotaReport::Available(snap) = report else {
            panic!("expected quota, got {report:?}");
        };
        assert_eq!(snap.plan.as_deref(), Some("SuperGrok Heavy"));
        assert_eq!(snap.windows.len(), 1);
        assert_eq!(
            snap.windows[0].kind,
            QuotaWindowKind::Rolling { minutes: 10_080 }
        );
        assert_eq!(snap.windows[0].used_percent, 42.5);
        assert_eq!(
            snap.windows[0].resets_at,
            Some(Utc.with_ymd_and_hms(2026, 12, 8, 0, 0, 0).unwrap())
        );
    }

    #[test]
    fn monthly_period_uses_reported_bounds_and_legacy_shape() {
        let now = Utc::now();
        let report = parse_billing(
            &json!({ "result": { "config": {
                "monthlyLimit": { "val": 2000 },
                "used": { "val": 500 },
                "billingPeriodStart": "2026-11-01T00:00:00Z",
                "billingPeriodEnd": "2026-12-01T00:00:00Z"
            } } }),
            now,
        );
        let QuotaReport::Available(snap) = report else {
            panic!("expected quota, got {report:?}");
        };
        assert_eq!(snap.windows[0].used_percent, 25.0);
        assert_eq!(
            snap.windows[0].kind,
            QuotaWindowKind::Rolling {
                minutes: 30 * 24 * 60
            }
        );
        assert!(snap.plan.is_none());
    }

    #[test]
    fn missing_usage_is_unavailable() {
        let now = Utc::now();
        for val in [
            json!({}),
            json!({ "config": null }),
            json!({ "config": { "currentPeriod": { "type": "USAGE_PERIOD_TYPE_WEEKLY" } } }),
            json!({ "config": { "used": { "val": 5 }, "monthlyLimit": {} } }),
        ] {
            assert!(
                matches!(parse_billing(&val, now), QuotaReport::Unavailable(_)),
                "{val}"
            );
        }
        // No period bounds: the window length is unknown, not guessed.
        let QuotaReport::Available(snap) =
            parse_billing(&json!({ "config": { "creditUsagePercent": 1.0 } }), now)
        else {
            panic!()
        };
        assert_eq!(
            snap.windows[0].kind,
            QuotaWindowKind::Rolling { minutes: 0 }
        );
        assert!(snap.windows[0].resets_at.is_none());
    }
}
