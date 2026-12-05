//! Quota Adapter: asks each agent for the usage limits of the logged-in
//! account, without running a turn.
//!
//! - Claude Code: the stream-json `get_usage` control request (with
//!   `skip_behaviors`, so the CLI does not scan local transcripts).
//! - Codex: `account/rateLimits/read` on `codex app-server`.
//! - Antigravity: the structured output of the CLI's `/usage` command.
//!
//! Only what the provider reports is returned; nothing is estimated.

use crate::discovery::json_lines_exchange;
use crate::provider_updates::detector::probe_version;
use crate::provider_updates::spec::normalized_command_name;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use same_acp::exec::{build_command, ExecTarget};
use same_core::{
    extract_semver, ProviderConfig, ProviderKind, QuotaReport, QuotaSnapshot, QuotaWindow,
    QuotaWindowKind, SemVer,
};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const QUOTA_TIMEOUT: Duration = Duration::from_secs(30);

const FIVE_HOURS: u32 = 5 * 60;
const SEVEN_DAYS: u32 = 7 * 24 * 60;

pub(crate) fn is_antigravity(provider: &ProviderConfig) -> bool {
    provider.kind == ProviderKind::Acp && normalized_command_name(&provider.command) == "agy"
}

/// Whether SAME has a quota adapter for this provider.
pub fn reports_quota(provider: &ProviderConfig) -> bool {
    matches!(
        provider.kind,
        ProviderKind::ClaudeCli | ProviderKind::CodexCli
    ) || is_antigravity(provider)
        || crate::grok::is_grok(provider)
}

/// Returns `provider`'s quota when run in `target`. An `Err` is a failure to
/// ask (the agent did not start or answer); a provider that cannot report
/// its quota gives [`QuotaReport::Unavailable`].
pub async fn fetch_quota(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Result<QuotaReport> {
    let fut = async {
        match provider.kind {
            ProviderKind::Acp if crate::grok::is_grok(provider) => {
                crate::grok::fetch_quota(provider, target, cwd).await
            }
            ProviderKind::Acp if is_antigravity(provider) => {
                fetch_antigravity(provider, target, cwd).await
            }
            ProviderKind::Acp => Ok(QuotaReport::Unavailable(
                "ACP agents do not report usage limits".to_string(),
            )),
            ProviderKind::ClaudeCli => fetch_claude(provider, target, cwd).await,
            ProviderKind::CodexCli => fetch_codex(provider, target, cwd).await,
        }
    };
    tokio::time::timeout(QUOTA_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow!("timed out"))?
}

async fn fetch_antigravity(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Result<QuotaReport> {
    // The configured arguments launch ACP. The slash command runs in print mode.
    // Print mode has no equivalent for these ACP account or backend settings.
    if provider
        .args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| {
            let name = arg.split('=').next().unwrap_or(arg);
            let Some(flag) = name.strip_prefix("--").or_else(|| name.strip_prefix('-')) else {
                return false;
            };
            matches!(
                flag.replace('_', "-").as_str(),
                "use-stubby-auth"
                    | "cloud-code-endpoint"
                    | "is-google3-workspace"
                    | "is-google-internal"
                    | "gemini-dir"
                    | "app-data-dir"
            )
        })
    {
        return Ok(QuotaReport::Unavailable(
            "Antigravity print mode cannot use this provider's ACP account or backend settings"
                .to_string(),
        ));
    }
    // Older versions can send the slash command to the model as a prompt.
    let minimum = SemVer::parse("1.1.11").expect("valid minimum Antigravity version");
    let version = probe_version(provider, target, cwd)
        .await
        .and_then(|version| extract_semver(&version));
    if version.is_none_or(|version| version < minimum) {
        return Ok(QuotaReport::Unavailable(
            "Antigravity /usage requires CLI version 1.1.11 or later".to_string(),
        ));
    }

    let args = ["--print", "/usage", "--output-format", "json"].map(str::to_string);
    let output = build_command(target, &provider.command, &args, cwd, &provider.env)
        .await
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("Failed to run '{}'", provider.command))?;
    if !output.status.success() {
        if output.status.code() == Some(2)
            && [&output.stdout, &output.stderr].iter().any(|stream| {
                let diagnostic = String::from_utf8_lossy(stream).to_ascii_lowercase();
                diagnostic.contains("gemini_api_key") || diagnostic.contains("api key")
            })
        {
            return Ok(QuotaReport::Unavailable(
                "Antigravity API-key logins do not have plan quotas".to_string(),
            ));
        }
        return Err(anyhow!("Antigravity /usage exited with {}", output.status));
    }
    let value =
        serde_json::from_slice(&output.stdout).context("Antigravity /usage did not return JSON")?;
    Ok(parse_antigravity_usage(&value, Utc::now()))
}

fn parse_antigravity_usage(value: &Value, now: DateTime<Utc>) -> QuotaReport {
    let unavailable =
        || QuotaReport::Unavailable("Antigravity /usage returned no quota data".to_string());
    if value["status"].as_str() != Some("SUCCESS")
        || value["command"]["name"].as_str() != Some("usage")
    {
        return unavailable();
    }
    let Some(groups) = value["command"]["data"]["groups"].as_array() else {
        return unavailable();
    };
    let mut windows = Vec::new();
    for group in groups {
        let (Some(model), Some(buckets)) = (
            group["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty()),
            group["buckets"].as_array(),
        ) else {
            continue;
        };
        for bucket in buckets {
            let minutes = match bucket["window"].as_str() {
                Some("weekly") => SEVEN_DAYS,
                Some("5h") => FIVE_HOURS,
                _ => continue,
            };
            let Some(remaining) = bucket["remaining_fraction"]
                .as_f64()
                .filter(|fraction| (0.0..=1.0).contains(fraction))
            else {
                continue;
            };
            let resets_at = bucket["reset_time"]
                .as_str()
                .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
                // The CLI uses the Unix epoch for a bucket without a scheduled reset.
                .filter(|time| time.timestamp() > 0)
                .map(|time| time.with_timezone(&Utc));
            windows.push(QuotaWindow {
                kind: QuotaWindowKind::Model {
                    minutes,
                    model: model.to_string(),
                },
                used_percent: (1.0 - remaining) * 100.0,
                resets_at,
            });
        }
    }
    if windows.is_empty() {
        return unavailable();
    }
    QuotaReport::Available(QuotaSnapshot {
        plan: None,
        windows,
        fetched_at: now,
    })
}

async fn fetch_claude(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Result<QuotaReport> {
    const REQ_ID: &str = "same-usage";
    json_lines_exchange(
        provider,
        target,
        cwd,
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
        &[
            json!({
                "type": "control_request",
                "request_id": "same-init",
                "request": { "subtype": "initialize" }
            }),
            json!({
                "type": "control_request",
                "request_id": REQ_ID,
                "request": { "subtype": "get_usage", "skip_behaviors": true }
            }),
        ],
        |val| {
            let resp = val.get("response")?;
            if val.get("type")?.as_str()? != "control_response"
                || resp.get("request_id")?.as_str()? != REQ_ID
            {
                return None;
            }
            Some(Ok(parse_claude_usage(resp, Utc::now())))
        },
    )
    .await
}

/// Parses the `response` object of a `get_usage` control response.
fn parse_claude_usage(resp: &Value, now: DateTime<Utc>) -> QuotaReport {
    if resp.get("subtype").and_then(Value::as_str) == Some("error") {
        // Older CLIs don't know `get_usage`; some contexts refuse it.
        let why = resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("get_usage is not supported");
        return QuotaReport::Unavailable(why.to_string());
    }
    let Some(usage) = resp.get("response") else {
        return QuotaReport::Unavailable("empty get_usage response".to_string());
    };
    if usage.get("rate_limits_available").and_then(Value::as_bool) != Some(true) {
        return QuotaReport::Unavailable(
            "No plan limits for this login (API key or unsupported plan)".to_string(),
        );
    }
    let limits = usage.get("rate_limits");
    let window = |key: &str, kind: QuotaWindowKind| {
        let w = limits?.get(key)?;
        Some(QuotaWindow {
            kind,
            used_percent: w.get("utilization")?.as_f64()?,
            resets_at: w
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc)),
        })
    };
    let model = |model: &str| QuotaWindowKind::Model {
        minutes: SEVEN_DAYS,
        model: model.to_string(),
    };
    let windows = [
        window(
            "five_hour",
            QuotaWindowKind::Rolling {
                minutes: FIVE_HOURS,
            },
        ),
        window(
            "seven_day",
            QuotaWindowKind::Rolling {
                minutes: SEVEN_DAYS,
            },
        ),
        window("seven_day_opus", model("Opus")),
        window("seven_day_sonnet", model("Sonnet")),
    ]
    .into_iter()
    .flatten()
    .collect();
    QuotaReport::Available(QuotaSnapshot {
        plan: usage
            .get("subscription_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        windows,
        fetched_at: now,
    })
}

async fn fetch_codex(
    provider: &ProviderConfig,
    target: &ExecTarget,
    cwd: &Path,
) -> Result<QuotaReport> {
    json_lines_exchange(
        provider,
        target,
        cwd,
        &["app-server"],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"clientInfo": {"name": "same", "version": env!("CARGO_PKG_VERSION")}}}),
            json!({"jsonrpc": "2.0", "method": "initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read", "params": null}),
        ],
        |val| {
            if val.get("id")?.as_i64()? != 2 {
                return None;
            }
            Some(Ok(parse_codex_rate_limits(val, Utc::now())))
        },
    )
    .await
}

/// Parses the JSON-RPC reply to `account/rateLimits/read`.
fn parse_codex_rate_limits(val: &Value, now: DateTime<Utc>) -> QuotaReport {
    if let Some(err) = val.get("error") {
        // E.g. API-key auth, which has no plan limits.
        let why = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("account/rateLimits/read failed");
        return QuotaReport::Unavailable(why.to_string());
    }
    let Some(main) = val.pointer("/result/rateLimits").filter(|v| v.is_object()) else {
        return QuotaReport::Unavailable("No rate limits for this login".to_string());
    };
    let main_id = main.get("limitId").and_then(Value::as_str);

    let mut windows = Vec::new();
    let mut push = |limit: &Value, model: Option<&str>| {
        for key in ["primary", "secondary"] {
            let Some(w) = limit.get(key).filter(|w| w.is_object()) else {
                continue;
            };
            let Some(used) = w.get("usedPercent").and_then(Value::as_f64) else {
                continue;
            };
            let minutes = w
                .get("windowDurationMins")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            windows.push(QuotaWindow {
                kind: match model {
                    Some(m) => QuotaWindowKind::Model {
                        minutes,
                        model: m.to_string(),
                    },
                    None => QuotaWindowKind::Rolling { minutes },
                },
                used_percent: used,
                resets_at: w
                    .get("resetsAt")
                    .and_then(Value::as_i64)
                    .and_then(|s| Utc.timestamp_opt(s, 0).single()),
            });
        }
    };
    push(main, None);
    // Separate limits (e.g. for one model) besides the account's main one.
    if let Some(by_id) = val
        .pointer("/result/rateLimitsByLimitId")
        .and_then(Value::as_object)
    {
        for (id, limit) in by_id {
            if Some(id.as_str()) == main_id {
                continue;
            }
            let name = ["limitName", "normalModelSlug"]
                .iter()
                .find_map(|k| limit.get(*k).and_then(Value::as_str))
                .unwrap_or(id);
            push(limit, Some(name));
        }
    }
    QuotaReport::Available(QuotaSnapshot {
        plan: main
            .get("planType")
            .and_then(Value::as_str)
            .map(str::to_string),
        windows,
        fetched_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_quota_checks_version_and_handles_api_key_exit() {
        use std::os::unix::fs::PermissionsExt;

        let mut provider = same_core::config::default_providers()
            .into_iter()
            .find(|provider| provider.id == "antigravity")
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let cli = temp.path().join("agy");
        provider.command = cli.to_string_lossy().into();
        for (version, command, expected) in [
            (
                "1.1.10",
                "exit 1",
                "Antigravity /usage requires CLI version 1.1.11 or later",
            ),
            (
                "1.1.11",
                "echo 'No quota for GEMINI_API_KEY' >&2; exit 2",
                "Antigravity API-key logins do not have plan quotas",
            ),
        ] {
            std::fs::write(
                &cli,
                format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo {version}; exit 0; fi\n{command}\n"),
            )
            .unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(
                fetch_quota(&provider, &ExecTarget::Host, temp.path())
                    .await
                    .unwrap(),
                QuotaReport::Unavailable(expected.to_string())
            );
        }
    }

    #[tokio::test]
    async fn antigravity_quota_skips_acp_account_and_backend_overrides() {
        let mut provider = same_core::config::default_providers()
            .into_iter()
            .find(|provider| provider.id == "antigravity")
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        provider.command = temp.path().join("agy").to_string_lossy().into();
        for arg in [
            "--use_stubby_auth",
            "-cloud_code_endpoint=https://example.invalid",
            "--gemini-dir=custom",
            "--app_data_dir=custom",
        ] {
            provider.args.truncate(1);
            provider.args.push(arg.to_string());
            assert!(matches!(
                fetch_quota(&provider, &ExecTarget::Host, temp.path()).await,
                Ok(QuotaReport::Unavailable(_))
            ));
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
    }

    #[test]
    fn claude_usage_reads_plan_windows() {
        let resp = json!({
            "subtype": "success",
            "request_id": "same-usage",
            "response": {
                "subscription_type": "pro",
                "rate_limits_available": true,
                "rate_limits": {
                    "five_hour": {"utilization": 10, "resets_at": "2026-01-01T05:00:00.5+00:00"},
                    "seven_day": {"utilization": 54.5, "resets_at": "2026-01-04T00:00:00+00:00"},
                    "seven_day_opus": null,
                    "seven_day_sonnet": {"utilization": 3, "resets_at": null},
                    "some_codename": {"utilization": 99}
                },
                "behaviors": null
            }
        });
        let QuotaReport::Available(snap) = parse_claude_usage(&resp, now()) else {
            panic!("expected a snapshot");
        };
        assert_eq!(snap.plan.as_deref(), Some("pro"));
        assert_eq!(snap.fetched_at, now());
        assert_eq!(snap.windows.len(), 3);
        assert_eq!(
            snap.windows[0].kind,
            QuotaWindowKind::Rolling {
                minutes: FIVE_HOURS
            }
        );
        assert_eq!(snap.windows[0].used_percent, 10.0);
        assert_eq!(
            snap.windows[0].resets_at.map(|d| d.timestamp()),
            Some(now().timestamp() + 5 * 3600)
        );
        assert_eq!(snap.windows[1].used_percent, 54.5);
        assert_eq!(
            snap.windows[2].kind,
            QuotaWindowKind::Model {
                minutes: SEVEN_DAYS,
                model: "Sonnet".into()
            }
        );
        assert_eq!(snap.windows[2].resets_at, None);
    }

    #[test]
    fn claude_usage_unavailable_cases() {
        let api_key = json!({"subtype": "success", "response": {"rate_limits_available": false}});
        assert!(matches!(
            parse_claude_usage(&api_key, now()),
            QuotaReport::Unavailable(_)
        ));
        let old_cli =
            json!({"subtype": "error", "error": "Unsupported control request subtype: get_usage"});
        assert_eq!(
            parse_claude_usage(&old_cli, now()),
            QuotaReport::Unavailable("Unsupported control request subtype: get_usage".into())
        );
    }

    #[test]
    fn codex_rate_limits_read_windows_and_plan() {
        let val = json!({"id": 2, "result": {
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": 5, "windowDurationMins": 300, "resetsAt": 1767243600},
                "secondary": {"usedPercent": 13, "windowDurationMins": 10080, "resetsAt": 1767830400},
                "planType": "plus"
            },
            "rateLimitsByLimitId": {
                "codex": {"limitId": "codex", "primary": {"usedPercent": 5, "windowDurationMins": 300}},
                "codex_other": {"limitId": "codex_other", "limitName": "GPT-Spark",
                    "primary": {"usedPercent": 40, "windowDurationMins": 300, "resetsAt": null},
                    "secondary": null}
            }
        }});
        let QuotaReport::Available(snap) = parse_codex_rate_limits(&val, now()) else {
            panic!("expected a snapshot");
        };
        assert_eq!(snap.plan.as_deref(), Some("plus"));
        assert_eq!(snap.windows.len(), 3);
        assert_eq!(
            snap.windows[0].kind,
            QuotaWindowKind::Rolling { minutes: 300 }
        );
        assert_eq!(snap.windows[0].used_percent, 5.0);
        assert_eq!(
            snap.windows[0].resets_at.map(|d| d.timestamp()),
            Some(1767243600)
        );
        assert_eq!(
            snap.windows[1].kind,
            QuotaWindowKind::Rolling { minutes: 10080 }
        );
        assert_eq!(
            snap.windows[2].kind,
            QuotaWindowKind::Model {
                minutes: 300,
                model: "GPT-Spark".into()
            }
        );
        assert_eq!(snap.windows[2].resets_at, None);
    }

    #[test]
    fn codex_rate_limits_unavailable_cases() {
        let err =
            json!({"id": 2, "error": {"code": -32600, "message": "not logged in with ChatGPT"}});
        assert_eq!(
            parse_codex_rate_limits(&err, now()),
            QuotaReport::Unavailable("not logged in with ChatGPT".into())
        );
        let none = json!({"id": 2, "result": {"rateLimits": null}});
        assert!(matches!(
            parse_codex_rate_limits(&none, now()),
            QuotaReport::Unavailable(_)
        ));
        let empty =
            json!({"id": 2, "result": {"rateLimits": {"primary": null, "secondary": null}}});
        let QuotaReport::Available(snap) = parse_codex_rate_limits(&empty, now()) else {
            panic!("expected a snapshot");
        };
        assert!(snap.windows.is_empty());
    }
}
