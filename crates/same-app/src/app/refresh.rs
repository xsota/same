//! Shared pieces of the Settings pages' background refreshes.
//!
//! Opening a Settings page (or pressing `Ctrl+,`) must never block the UI thread on
//! SQLite or disk I/O. Each page therefore loads on `rt.spawn_blocking` and posts its
//! result back through `UiAsyncMsg`, tagged with a [`RefreshGeneration`] so only the
//! latest request is ever applied: rapid tab switches, clicks, or a synchronous reload
//! after a mutation all bump the generation and turn older in-flight results stale.

/// Monotonic tag for background refreshes; only a result carrying the current value
/// may be applied.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RefreshGeneration(u64);

impl RefreshGeneration {
    /// Starts a new request, turning every earlier one stale. Returns its tag.
    pub(super) fn bump(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }

    /// Whether a result tagged `generation` belongs to the latest request.
    pub(super) fn is_current(self, generation: u64) -> bool {
        self.0 == generation
    }
}

/// Keeps `current` when it is still among `items`, otherwise falls back to the first
/// item (or `None` for an empty list).
pub(super) fn reconcile_selection<T>(
    current: Option<&str>,
    items: &[T],
    id: impl Fn(&T) -> &str,
) -> Option<String> {
    current
        .filter(|sel| items.iter().any(|item| id(item) == *sel))
        .map(str::to_string)
        .or_else(|| items.first().map(|item| id(item).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bump_makes_earlier_generations_stale() {
        let mut gen = RefreshGeneration::default();
        let first = gen.bump();
        assert!(gen.is_current(first));
        let second = gen.bump();
        assert!(!gen.is_current(first));
        assert!(gen.is_current(second));
    }

    #[test]
    fn bump_wraps_without_panicking() {
        let mut gen = RefreshGeneration(u64::MAX);
        let next = gen.bump();
        assert_eq!(next, 0);
        assert!(gen.is_current(0));
        assert!(!gen.is_current(u64::MAX));
    }

    #[test]
    fn reconcile_keeps_present_selection() {
        let items = ["a", "b", "c"];
        assert_eq!(
            reconcile_selection(Some("b"), &items, |s| s),
            Some("b".to_string())
        );
    }

    #[test]
    fn reconcile_falls_back_to_first_when_missing_or_unset() {
        let items = ["a", "b"];
        assert_eq!(
            reconcile_selection(Some("gone"), &items, |s| s),
            Some("a".to_string())
        );
        assert_eq!(
            reconcile_selection(None, &items, |s| s),
            Some("a".to_string())
        );
    }

    #[test]
    fn reconcile_empty_list_clears_selection() {
        let items: [&str; 0] = [];
        assert_eq!(reconcile_selection(Some("a"), &items, |s| s), None);
    }
}
