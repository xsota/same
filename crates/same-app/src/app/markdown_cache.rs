//! Bounded cache of parsed markdown `TextViewState`s for previews rendered from `&self`
//! render helpers (Skills previews, plan cards).
//!
//! Each slot keeps one `TextViewState` entity alive for its key, so a re-render hands
//! the existing parsed document to `TextView::new` without re-allocating the source
//! or rebuilding element state. When the source changes, the same entity gets the
//! new text through `set_text`, which re-parses only then and keeps selection and
//! scroll handling inside one entity.
//!
//! Theme and style changes need no invalidation: `TextView` resolves the theme's
//! `TextViewStyle` on every layout and pushes it into the state when it differs,
//! for cached states and `TextView::markdown` alike. This matches the chat feed's
//! `session_markdown_views`, which is likewise never cleared on theme changes.

use super::SameAppView;
use gpui::{AppContext as _, Context, Entity, Subscription};
use gpui_component::text::TextViewState;
use std::cell::RefCell;
use std::collections::VecDeque;

struct Slot<S> {
    key: String,
    text: String,
    state: S,
    /// Re-renders the owning view when the state notifies (a background parse of a
    /// large document or a streamed append landed), as `use_keyed_state` would.
    _observer: Option<Subscription>,
}

/// What [`MarkdownViewCache::lookup`] found for a key.
enum Lookup<S> {
    /// Cached with the same source.
    Hit(S),
    /// Cached with a different source; the slot now records the new source and the
    /// caller must push it into the returned state.
    Changed(S),
    /// Not cached.
    Miss,
}

/// LRU-bounded `key → (source, state)` map behind a `RefCell` so `&self` render
/// helpers can use it.
pub(super) struct MarkdownViewCache<S = Entity<TextViewState>> {
    capacity: usize,
    slots: RefCell<VecDeque<Slot<S>>>,
}

impl<S: Clone> MarkdownViewCache<S> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            slots: RefCell::new(VecDeque::new()),
        }
    }

    fn lookup(&self, key: &str, text: &str) -> Lookup<S> {
        let mut slots = self.slots.borrow_mut();
        let Some(pos) = slots.iter().position(|s| s.key == key) else {
            return Lookup::Miss;
        };
        let Some(mut slot) = slots.remove(pos) else {
            return Lookup::Miss;
        };
        let state = slot.state.clone();
        let changed = slot.text != text;
        if changed {
            slot.text.clear();
            slot.text.push_str(text);
        }
        slots.push_back(slot);
        if changed {
            Lookup::Changed(state)
        } else {
            Lookup::Hit(state)
        }
    }

    fn insert(&self, key: &str, text: &str, state: S, observer: Option<Subscription>) {
        let mut slots = self.slots.borrow_mut();
        slots.retain(|s| s.key != key);
        while slots.len() >= self.capacity {
            slots.pop_front();
        }
        slots.push_back(Slot {
            key: key.to_string(),
            text: text.to_string(),
            state,
            _observer: observer,
        });
    }

    /// Drops every cached state.
    pub(super) fn clear(&self) {
        self.slots.borrow_mut().clear();
    }

    #[cfg(test)]
    fn keys(&self) -> Vec<String> {
        self.slots.borrow().iter().map(|s| s.key.clone()).collect()
    }
}

impl MarkdownViewCache<Entity<TextViewState>> {
    /// Like [`Self::state_for`], but also calls `on_parsed` whenever the parsed
    /// document changes, for owners that must remeasure a virtualized row.
    pub(super) fn state_for_tracked(
        &self,
        key: &str,
        text: &str,
        cx: &mut Context<SameAppView>,
        on_parsed: impl Fn(&mut SameAppView) + 'static,
    ) -> Entity<TextViewState> {
        if !self.lookup_exists(key) {
            let state = cx.new(|cx| TextViewState::markdown(text, cx));
            let mut rendered = state.read(cx).rendered_text();
            let observer = cx.observe(&state, move |view, state, cx| {
                let next = state.read(cx).rendered_text();
                if next != rendered {
                    rendered = next;
                    on_parsed(view);
                }
                cx.notify();
            });
            self.insert(key, text, state.clone(), Some(observer));
            return state;
        }
        self.state_for(key, text, cx)
    }

    fn lookup_exists(&self, key: &str) -> bool {
        self.slots.borrow().iter().any(|s| s.key == key)
    }

    /// The parsed markdown state for `key`, created on first use and updated in place
    /// when `text` differs from what it was last given.
    pub(super) fn state_for(
        &self,
        key: &str,
        text: &str,
        cx: &mut Context<SameAppView>,
    ) -> Entity<TextViewState> {
        match self.lookup(key, text) {
            Lookup::Hit(state) => state,
            Lookup::Changed(state) => {
                state.update(cx, |s, cx| s.set_text(text, cx));
                state
            }
            Lookup::Miss => {
                let state = cx.new(|cx| TextViewState::markdown(text, cx));
                let observer = cx.observe(&state, |_, _, cx| cx.notify());
                self.insert(key, text, state.clone(), Some(observer));
                state
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates `state_for` with plain counters instead of entities: returns the
    /// state id and whether the source had to be pushed into it.
    fn get(cache: &MarkdownViewCache<u32>, next: &mut u32, key: &str, text: &str) -> (u32, bool) {
        match cache.lookup(key, text) {
            Lookup::Hit(s) => (s, false),
            Lookup::Changed(s) => (s, true),
            Lookup::Miss => {
                *next += 1;
                cache.insert(key, text, *next, None);
                (*next, true)
            }
        }
    }

    #[test]
    fn same_source_reuses_state_without_update() {
        let cache = MarkdownViewCache::new(4);
        let mut next = 0;
        let (a, _) = get(&cache, &mut next, "k", "# hi");
        assert_eq!(get(&cache, &mut next, "k", "# hi"), (a, false));
    }

    #[test]
    fn changed_source_updates_same_state() {
        let cache = MarkdownViewCache::new(4);
        let mut next = 0;
        let (a, _) = get(&cache, &mut next, "k", "# one");
        assert_eq!(get(&cache, &mut next, "k", "# two"), (a, true));
        // The new source is remembered.
        assert_eq!(get(&cache, &mut next, "k", "# two"), (a, false));
    }

    #[test]
    fn evicts_least_recently_used_beyond_capacity() {
        let cache = MarkdownViewCache::new(2);
        let mut next = 0;
        get(&cache, &mut next, "a", "1");
        get(&cache, &mut next, "b", "2");
        // Touch `a` so `b` becomes the eviction candidate.
        get(&cache, &mut next, "a", "1");
        get(&cache, &mut next, "c", "3");
        assert_eq!(cache.keys(), vec!["a".to_string(), "c".to_string()]);
    }

    #[test]
    fn clear_drops_all_slots() {
        let cache = MarkdownViewCache::new(2);
        let mut next = 0;
        get(&cache, &mut next, "a", "1");
        cache.clear();
        assert!(cache.keys().is_empty());
        let (fresh, pushed) = get(&cache, &mut next, "a", "1");
        assert_eq!((fresh, pushed), (2, true));
    }
}
