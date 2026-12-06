//! Slash commands per agent, for the composer's `/` suggestions.
//!
//! - ACP agents announce theirs in `available_commands_update`.
//! - Claude Code lists them in the stream-json `initialize` response, and
//!   runs one when a prompt is just `/name args`.
//! - Codex's app-server has no command list or text commands; SAME offers
//!   the ones that map onto an app-server request ([`CodexCommand`]).

use same_core::SlashCommandInfo;
use serde_json::{json, Value};

/// The commands Claude Code reported in its `initialize` control response
/// (`resp` is the message's `response` object). Internal ones (a `__`
/// prefix) are left out.
pub fn parse_claude_commands(resp: &Value) -> Vec<SlashCommandInfo> {
    let Some(list) = resp.pointer("/response/commands").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|c| {
            let name = c.get("name")?.as_str()?.trim();
            if name.is_empty() || name.starts_with("__") {
                return None;
            }
            let text = |k: &str| {
                c.get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            Some(SlashCommandInfo {
                name: name.to_string(),
                description: text("description").unwrap_or_default(),
                argument_hint: text("argumentHint"),
            })
        })
        .collect()
}

/// A Codex slash command SAME runs through an app-server request instead of
/// a `turn/start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexCommand {
    /// `thread/compact/start`: summarise the thread to free context.
    Compact,
    /// `review/start` on the session's thread.
    Review(CodexReviewTarget),
}

/// What `/review` looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexReviewTarget {
    /// Staged, unstaged and untracked changes (`/review`).
    UncommittedChanges,
    /// The branch's changes against `base` (`/review base <branch>`).
    BaseBranch(String),
    /// One commit (`/review commit <sha>`).
    Commit(String),
    /// Free-form instructions (`/review <text>`).
    Custom(String),
}

impl CodexCommand {
    /// The app-server request that runs the command on `thread_id`.
    pub(crate) fn request(&self, thread_id: &str) -> (&'static str, Value) {
        match self {
            Self::Compact => ("thread/compact/start", json!({ "threadId": thread_id })),
            Self::Review(target) => {
                let target = match target {
                    CodexReviewTarget::UncommittedChanges => {
                        json!({ "type": "uncommittedChanges" })
                    }
                    CodexReviewTarget::BaseBranch(branch) => {
                        json!({ "type": "baseBranch", "branch": branch })
                    }
                    CodexReviewTarget::Commit(sha) => json!({ "type": "commit", "sha": sha }),
                    CodexReviewTarget::Custom(text) => {
                        json!({ "type": "custom", "instructions": text })
                    }
                };
                (
                    "review/start",
                    json!({ "threadId": thread_id, "target": target, "delivery": "inline" }),
                )
            }
        }
    }
}

/// The Codex commands SAME offers in the composer.
pub fn codex_slash_commands() -> Vec<SlashCommandInfo> {
    vec![
        SlashCommandInfo {
            name: "compact".to_string(),
            description: "Summarize the conversation to free up context".to_string(),
            argument_hint: None,
        },
        SlashCommandInfo {
            name: "review".to_string(),
            description: "Review uncommitted changes, a branch, a commit, or by instructions"
                .to_string(),
            argument_hint: Some("[base <branch> | commit <sha> | instructions]".to_string()),
        },
    ]
}

/// Reads a typed prompt as a Codex command, e.g. `/review base main`.
pub fn parse_codex_command(text: &str) -> Option<CodexCommand> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    match name {
        "compact" if args.is_empty() => Some(CodexCommand::Compact),
        "review" => {
            let (kind, value) = match args.split_once(char::is_whitespace) {
                Some((k, v)) => (k, v.trim()),
                None => (args, ""),
            };
            let target = match kind {
                "" => CodexReviewTarget::UncommittedChanges,
                "base" if !value.is_empty() && !value.contains(char::is_whitespace) => {
                    CodexReviewTarget::BaseBranch(value.to_string())
                }
                "commit" if !value.is_empty() && !value.contains(char::is_whitespace) => {
                    CodexReviewTarget::Commit(value.to_string())
                }
                _ => CodexReviewTarget::Custom(args.to_string()),
            };
            Some(CodexCommand::Review(target))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_commands_read_initialize_and_skip_internal() {
        let resp = json!({"subtype": "success",
        "response": {"commands": [
            {"name": "compact", "description": "Clear history but keep a summary", "argumentHint": "<instructions>"},
            {"name": "__remote-workflow", "description": ""},
            {"name": "context", "description": "Show context usage", "argumentHint": ""},
        ]}});
        let cmds = parse_claude_commands(&resp);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "compact");
        assert_eq!(cmds[0].argument_hint.as_deref(), Some("<instructions>"));
        assert_eq!(cmds[1].name, "context");
        assert_eq!(cmds[1].argument_hint, None);
        assert!(parse_claude_commands(&json!({})).is_empty());
    }

    #[test]
    fn codex_commands_parse_targets() {
        use CodexReviewTarget::*;
        let review = |t| Some(CodexCommand::Review(t));
        assert_eq!(parse_codex_command("/compact"), Some(CodexCommand::Compact));
        assert_eq!(parse_codex_command("/compact now"), None);
        assert_eq!(parse_codex_command("/review"), review(UncommittedChanges));
        assert_eq!(
            parse_codex_command("/review base main"),
            review(BaseBranch("main".into()))
        );
        assert_eq!(
            parse_codex_command("/review commit abc123"),
            review(Commit("abc123".into()))
        );
        assert_eq!(
            parse_codex_command("/review focus on error handling"),
            review(Custom("focus on error handling".into()))
        );
        // "base" alone is an instruction, not a target.
        assert_eq!(
            parse_codex_command("/review base"),
            review(Custom("base".into()))
        );
        assert_eq!(parse_codex_command("/reviewer"), None);
        assert_eq!(parse_codex_command("/home/sota/file"), None);
        assert_eq!(parse_codex_command("review"), None);
    }

    #[test]
    fn codex_requests_match_app_server_methods() {
        assert_eq!(
            CodexCommand::Compact.request("t1"),
            ("thread/compact/start", json!({"threadId": "t1"}))
        );
        let (method, params) =
            CodexCommand::Review(CodexReviewTarget::BaseBranch("main".into())).request("t1");
        assert_eq!(method, "review/start");
        assert_eq!(
            params["target"],
            json!({"type": "baseBranch", "branch": "main"})
        );
        assert_eq!(params["delivery"], "inline");
    }
}
