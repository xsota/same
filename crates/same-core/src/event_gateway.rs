use chrono::Utc;
use same_ext_api::{EventTopic, PublicExtensionEvent, SessionOutcome};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::context::ContextManager;
use crate::events::SameEvent;
use crate::models::ToolCallStatus;

const RATE_BURST: f64 = 20.0;
const RATE_REFILL_PER_SEC: f64 = 60.0;

#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn new() -> Self {
        Self {
            tokens: RATE_BURST,
            last: Instant::now(),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * RATE_REFILL_PER_SEC).min(RATE_BURST);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExtensionSubscriptionPolicy {
    pub topics: HashSet<EventTopic>,
    pub allow_session_metadata: bool,
    bucket: TokenBucket,
    pub dropped_count: u64,
}

impl ExtensionSubscriptionPolicy {
    pub fn new(topics: HashSet<EventTopic>, allow_session_metadata: bool) -> Self {
        Self {
            topics,
            allow_session_metadata,
            bucket: TokenBucket::new(),
            dropped_count: 0,
        }
    }
}

/// Translates internal Kernel `SameEvent`s into sanitized `PublicExtensionEvent`s and
/// filters/rate-limits delivery per extension according to granted capabilities.
#[derive(Debug, Default)]
pub struct EventGateway {
    subscriptions: HashMap<String, ExtensionSubscriptionPolicy>,
}

impl EventGateway {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_subscription(
        &mut self,
        extension_id: impl Into<String>,
        topics: HashSet<EventTopic>,
        allow_session_metadata: bool,
    ) {
        self.subscriptions.insert(
            extension_id.into(),
            ExtensionSubscriptionPolicy::new(topics, allow_session_metadata),
        );
    }

    pub fn remove_subscription(&mut self, extension_id: &str) {
        self.subscriptions.remove(extension_id);
    }

    pub fn clear(&mut self) {
        self.subscriptions.clear();
    }

    /// Sanitizes an internal `SameEvent` into a public extension event if publishable.
    /// Conversation message deltas, thinking chunks, permission prompts, and raw tool
    /// arguments/outputs are strictly dropped.
    pub fn sanitize_same_event(event: &SameEvent) -> Option<PublicExtensionEvent> {
        let timestamp = Utc::now().to_rfc3339();
        match event {
            SameEvent::SessionStarted {
                session_id,
                provider_id,
            } => Some(PublicExtensionEvent::SessionStarted {
                session_id: session_id.clone(),
                project_id: None,
                provider_id: provider_id.clone(),
                timestamp,
            }),
            SameEvent::SessionCompleted {
                session_id,
                stop_reason,
            } => Some(PublicExtensionEvent::SessionFinished {
                session_id: session_id.clone(),
                outcome: SessionOutcome::Completed,
                stop_reason: stop_reason.as_deref().map(|s| sanitize_summary(s, 120)),
                timestamp,
            }),
            SameEvent::SessionCancelled { session_id } => {
                Some(PublicExtensionEvent::SessionFinished {
                    session_id: session_id.clone(),
                    outcome: SessionOutcome::Cancelled,
                    stop_reason: None,
                    timestamp,
                })
            }
            SameEvent::SessionFailed { session_id, error } => {
                Some(PublicExtensionEvent::SessionFinished {
                    session_id: session_id.clone(),
                    outcome: SessionOutcome::Failed,
                    stop_reason: Some(sanitize_summary(error, 200)),
                    timestamp,
                })
            }
            SameEvent::SessionStatusChanged { session_id, status } => {
                Some(PublicExtensionEvent::AgentStateChanged {
                    session_id: session_id.clone(),
                    status: status.as_str().to_string(),
                    timestamp,
                })
            }
            SameEvent::ToolCallUpdated {
                session_id,
                tool_call,
            } => {
                if !matches!(
                    tool_call.status,
                    ToolCallStatus::Completed | ToolCallStatus::Failed | ToolCallStatus::Denied
                ) {
                    return None;
                }
                let status = match tool_call.status {
                    ToolCallStatus::Completed => "completed",
                    ToolCallStatus::Failed => "failed",
                    ToolCallStatus::Denied => "denied",
                    _ => return None,
                };
                Some(PublicExtensionEvent::ToolCompleted {
                    session_id: session_id.clone(),
                    tool_name: sanitize_summary(&tool_call.title, 120),
                    status: status.to_string(),
                    timestamp,
                })
            }
            SameEvent::ExtensionStateChanged {
                extension_id,
                enabled,
            } => Some(PublicExtensionEvent::ExtensionStateChanged {
                extension_id: extension_id.clone(),
                enabled: *enabled,
                timestamp,
            }),
            // Internal / sensitive events are never exposed.
            _ => None,
        }
    }

    pub fn project_switched_event(project_id: impl Into<String>) -> PublicExtensionEvent {
        PublicExtensionEvent::ProjectSwitched {
            project_id: project_id.into(),
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    /// Returns `(extension_id, event)` pairs authorized to receive `public_event`.
    pub fn route_public_event(
        &mut self,
        public_event: &PublicExtensionEvent,
    ) -> Vec<(String, PublicExtensionEvent)> {
        let topic = public_event.topic();
        let needs_meta = public_event.requires_session_metadata();
        let now = Instant::now();
        let mut out = Vec::new();
        for (ext_id, policy) in &mut self.subscriptions {
            if !policy.topics.contains(&topic) {
                continue;
            }
            if needs_meta && !policy.allow_session_metadata {
                continue;
            }
            if !policy.bucket.allow(now) {
                policy.dropped_count += 1;
                continue;
            }
            out.push((ext_id.clone(), public_event.clone()));
        }
        out
    }

    pub fn dropped_count(&self, extension_id: &str) -> u64 {
        self.subscriptions
            .get(extension_id)
            .map(|p| p.dropped_count)
            .unwrap_or(0)
    }
}

fn sanitize_summary(raw: &str, max_chars: usize) -> String {
    let redacted = ContextManager::redact_secrets(raw);
    let trimmed = redacted.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ToolCallRecord, ToolCallStatus};

    #[test]
    fn sanitizes_tool_calls_and_blocks_message_deltas() {
        assert!(EventGateway::sanitize_same_event(&SameEvent::MessageDelta {
            session_id: "s1".into(),
            text: "secret chat body".into(),
        })
        .is_none());

        assert!(
            EventGateway::sanitize_same_event(&SameEvent::ThinkingDelta {
                session_id: "s1".into(),
                text: "internal reasoning".into(),
            })
            .is_none()
        );

        let tool_ev = SameEvent::ToolCallUpdated {
            session_id: "s1".into(),
            tool_call: ToolCallRecord {
                id: "tc1".into(),
                title: "read_file".into(),
                kind: None,
                status: ToolCallStatus::Completed,
                input: Some(r#"{"path":"/etc/passwd","api_key":"sk-12345678901234567890"}"#.into()),
                output: Some("super secret file contents".into()),
            },
        };
        let sanitized = EventGateway::sanitize_same_event(&tool_ev).unwrap();
        let json = serde_json::to_string(&sanitized).unwrap();
        assert!(!json.contains("passwd"));
        assert!(!json.contains("super secret"));
        assert!(!json.contains("sk-123456"));
    }

    #[test]
    fn enforces_topic_capability_and_rate_limit() {
        let mut gw = EventGateway::new();
        gw.set_subscription(
            "dev.example.a",
            HashSet::from([EventTopic::SessionStarted]),
            true,
        );
        gw.set_subscription(
            "dev.example.no_meta",
            HashSet::from([EventTopic::SessionStarted]),
            false,
        );

        let ev = EventGateway::sanitize_same_event(&SameEvent::SessionStarted {
            session_id: "s1".into(),
            provider_id: "claude".into(),
        })
        .unwrap();
        let routed = gw.route_public_event(&ev);
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].0, "dev.example.a");

        // Burst limit is 20: sending 25 more drops the excess.
        for _ in 0..25 {
            let _ = gw.route_public_event(&ev);
        }
        assert!(gw.dropped_count("dev.example.a") >= 5);
    }
}
