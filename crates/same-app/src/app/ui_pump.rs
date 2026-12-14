//! Frame pacing of the `ui_rx` pump that applies background results to the view.
//!
//! Each `cx.notify()` re-renders the whole `SameAppView`, so a stream of token deltas
//! must not notify once per delta. A batch holding nothing but streaming output
//! ([`is_streaming_msg`]) that arrives within [`STREAM_FRAME`] of the last notify waits
//! out the rest of that frame, collecting more messages, and flushes once. Any other
//! message (a prompt starting, a turn ending, a permission request, a Settings load, …)
//! flushes at once, so interactive feedback never waits.

use super::UiAsyncMsg;
use same_core::SameEvent;
use std::time::{Duration, Instant};

/// Minimum spacing of notifies caused by streaming output (~60 fps).
pub(super) const STREAM_FRAME: Duration = Duration::from_millis(16);

/// Whether `msg` is high-frequency streaming output that may wait for the next frame.
pub(super) fn is_streaming_msg(msg: &UiAsyncMsg) -> bool {
    matches!(
        msg,
        UiAsyncMsg::Event(
            SameEvent::MessageDelta { .. }
                | SameEvent::ThinkingDelta { .. }
                | SameEvent::AgentLog { .. }
        )
    )
}

/// How long a streaming-only batch should wait before notifying: the rest of the frame
/// started by the last notify, or `None` to notify now.
pub(super) fn stream_coalesce_wait(last_notify: Option<Instant>, now: Instant) -> Option<Duration> {
    let elapsed = now.saturating_duration_since(last_notify?);
    STREAM_FRAME
        .checked_sub(elapsed)
        .filter(|left| !left.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta() -> UiAsyncMsg {
        UiAsyncMsg::Event(SameEvent::MessageDelta {
            session_id: "s".into(),
            text: "t".into(),
        })
    }

    #[test]
    fn streaming_output_is_deferrable_and_lifecycle_events_are_not() {
        assert!(is_streaming_msg(&delta()));
        assert!(is_streaming_msg(&UiAsyncMsg::Event(
            SameEvent::ThinkingDelta {
                session_id: "s".into(),
                text: "t".into(),
            }
        )));
        assert!(is_streaming_msg(&UiAsyncMsg::Event(SameEvent::AgentLog {
            session_id: None,
            provider_id: "p".into(),
            line: "l".into(),
        })));
        assert!(!is_streaming_msg(&UiAsyncMsg::Event(
            SameEvent::SessionCompleted {
                session_id: "s".into(),
                stop_reason: None,
            }
        )));
        assert!(!is_streaming_msg(&UiAsyncMsg::Event(
            SameEvent::SessionCancelled {
                session_id: "s".into(),
            }
        )));
    }

    #[test]
    fn first_notify_is_never_delayed() {
        assert_eq!(stream_coalesce_wait(None, Instant::now()), None);
    }

    #[test]
    fn waits_only_for_the_rest_of_the_frame() {
        let start = Instant::now();
        let wait = stream_coalesce_wait(Some(start), start + Duration::from_millis(4));
        assert_eq!(wait, Some(Duration::from_millis(12)));
        assert_eq!(
            stream_coalesce_wait(Some(start), start + STREAM_FRAME),
            None
        );
        assert_eq!(
            stream_coalesce_wait(Some(start), start + Duration::from_millis(40)),
            None
        );
    }
}
