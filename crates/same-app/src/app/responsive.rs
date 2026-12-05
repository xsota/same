//! Window-width breakpoints and small pure layout helpers shared by every screen.
//!
//! The root `render` stores the current viewport width in
//! [`SameAppView::viewport_width`](super::SameAppView); render functions read it through
//! [`SameAppView::breakpoint`](super::SameAppView::breakpoint) so they do not need a
//! `Window` parameter. All decisions live in pure functions so they can be unit-tested.

/// Width below which the layout is [`Breakpoint::Compact`].
pub(super) const COMPACT_MAX_WIDTH: f32 = 960.0;
/// Width from which the layout is [`Breakpoint::Wide`].
pub(super) const WIDE_MIN_WIDTH: f32 = 1280.0;
/// Width of a collapsed sidebar / Board rail (icon rail).
pub(super) const RAIL_COLLAPSED_WIDTH: f32 = 56.0;
/// Width of the expanded chat sidebar.
pub(super) const SIDEBAR_WIDTH: f32 = 272.0;
/// Width of the expanded Quest Board left rail.
pub(super) const BOARD_RAIL_WIDTH: f32 = 244.0;
/// Margin kept around a modal so it never touches the window edges.
pub(super) const MODAL_MARGIN: f32 = 32.0;
/// Smallest width the main content column (chat feed / Board body) should keep.
pub(super) const MAIN_MIN_WIDTH: f32 = 420.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Breakpoint {
    /// `< 960px`: side rails collapse to icons, side panes become overlay drawers.
    Compact,
    /// `960..1280px`: side rails stay, the Board right pane becomes an overlay drawer.
    Medium,
    /// `>= 1280px`: everything docked.
    Wide,
}

impl Breakpoint {
    pub(super) fn from_width(width: f32) -> Self {
        if !width.is_finite() || width <= 0.0 {
            // Before the first layout the width is unknown: assume a roomy window.
            Breakpoint::Wide
        } else if width < COMPACT_MAX_WIDTH {
            Breakpoint::Compact
        } else if width < WIDE_MIN_WIDTH {
            Breakpoint::Medium
        } else {
            Breakpoint::Wide
        }
    }

    pub(super) fn is_compact(self) -> bool {
        self == Breakpoint::Compact
    }

    /// Side rails (chat sidebar, Board left rail) collapse to a 56px icon rail by default.
    pub(super) fn auto_collapse_rail(self) -> bool {
        self == Breakpoint::Compact
    }

    /// How many auxiliary toolbar buttons stay visible before the rest move into `⋯`.
    pub(super) fn visible_aux_actions(self) -> usize {
        match self {
            Breakpoint::Compact => 0,
            Breakpoint::Medium => 2,
            Breakpoint::Wide => usize::MAX,
        }
    }
}

/// Whether a collapsible rail is expanded: the user's explicit choice wins, otherwise the
/// breakpoint default applies (so a user can still open the sidebar in a narrow window).
pub(super) fn rail_expanded(user_choice: Option<bool>, bp: Breakpoint) -> bool {
    user_choice.unwrap_or(!bp.auto_collapse_rail())
}

/// Width of a modal that wants `desired` px: `min(desired, viewport - 32px)`, never below
/// a usable floor (when the window itself is tinier than the floor, the viewport wins).
pub(super) fn modal_width(desired: f32, viewport: f32) -> f32 {
    const FLOOR: f32 = 280.0;
    if viewport <= 0.0 || !viewport.is_finite() {
        return desired;
    }
    let available = (viewport - MODAL_MARGIN).max(0.0);
    desired.min(available).max(FLOOR.min(available))
}

/// Width a docked side pane may use so the main column keeps [`MAIN_MIN_WIDTH`]:
/// `None` means the pane does not fit docked and should become an overlay drawer.
pub(super) fn docked_pane_width(
    preferred: f32,
    min_pane: f32,
    viewport: f32,
    other_chrome: f32,
) -> Option<f32> {
    let room = viewport - other_chrome - MAIN_MIN_WIDTH;
    if room >= preferred {
        Some(preferred)
    } else if room >= min_pane {
        Some(room)
    } else {
        None
    }
}

/// Width of a master list pane (Memory / MCP / Skills) that wants `desired` px, so the
/// detail pane next to it keeps room in narrow windows.
pub(super) fn list_pane_width(desired: f32, bp: Breakpoint) -> f32 {
    match bp {
        Breakpoint::Compact => desired.min(240.0),
        Breakpoint::Medium => desired.min(280.0),
        Breakpoint::Wide => desired,
    }
}

/// Outer padding of a settings page.
pub(super) fn page_padding(bp: Breakpoint) -> f32 {
    if bp.is_compact() {
        12.0
    } else {
        24.0
    }
}

/// Layout of a resizable right pane: `(width, as_overlay)`. Docked (shrunk down to
/// `min_pane` if needed) while the main column keeps [`MAIN_MIN_WIDTH`]; otherwise an
/// overlay drawer as wide as the preferred width allows inside the window.
pub(super) fn right_pane_layout(
    preferred: f32,
    min_pane: f32,
    viewport: f32,
    left_chrome: f32,
) -> (f32, bool) {
    if viewport <= 0.0 || !viewport.is_finite() {
        return (preferred, false);
    }
    match docked_pane_width(preferred, min_pane, viewport, left_chrome) {
        Some(w) => (w, false),
        None => {
            let max = (viewport - RAIL_COLLAPSED_WIDTH - 16.0).max(0.0);
            (preferred.min(max).max(min_pane.min(max)), true)
        }
    }
}

/// Splits `count` auxiliary actions (in priority order) into how many stay inline and how
/// many fold into the `⋯` overflow menu.
pub(super) fn split_aux_actions(count: usize, bp: Breakpoint) -> (usize, usize) {
    let inline = count.min(bp.visible_aux_actions());
    (inline, count - inline)
}

impl super::SameAppView {
    /// Breakpoint of the current window width (captured at the top of `render`).
    pub(super) fn breakpoint(&self) -> Breakpoint {
        Breakpoint::from_width(self.viewport_width)
    }

    /// Whether the chat sidebar is expanded (else a 56px icon rail).
    pub(super) fn sidebar_expanded(&self) -> bool {
        rail_expanded(self.sidebar_user_expanded, self.breakpoint())
    }

    /// Whether the Quest Board left rail is expanded (else a 56px icon rail).
    pub(super) fn board_rail_expanded(&self) -> bool {
        rail_expanded(self.board_rail_user_expanded, self.breakpoint())
    }

    /// Width of a master list pane (see [`list_pane_width`]).
    pub(super) fn list_pane_w(&self, desired: f32) -> gpui::Pixels {
        gpui::px(list_pane_width(desired, self.breakpoint()))
    }

    /// Outer padding of a settings page (see [`page_padding`]).
    pub(super) fn page_padding(&self) -> gpui::Pixels {
        gpui::px(page_padding(self.breakpoint()))
    }

    /// Whether the settings navigation shows icons only.
    pub(super) fn settings_nav_compact(&self) -> bool {
        self.breakpoint().is_compact()
    }

    /// Width for a modal / centered card that would like `desired` px.
    pub(super) fn modal_w(&self, desired: f32) -> gpui::Pixels {
        gpui::px(modal_width(desired, self.viewport_width))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_follow_the_documented_thresholds() {
        assert_eq!(Breakpoint::from_width(640.0), Breakpoint::Compact);
        assert_eq!(Breakpoint::from_width(959.9), Breakpoint::Compact);
        assert_eq!(Breakpoint::from_width(960.0), Breakpoint::Medium);
        assert_eq!(Breakpoint::from_width(1279.0), Breakpoint::Medium);
        assert_eq!(Breakpoint::from_width(1280.0), Breakpoint::Wide);
        assert_eq!(Breakpoint::from_width(2560.0), Breakpoint::Wide);
        // Unknown width (before the first frame) is treated as Wide.
        assert_eq!(Breakpoint::from_width(0.0), Breakpoint::Wide);
        assert_eq!(Breakpoint::from_width(f32::NAN), Breakpoint::Wide);
    }

    #[test]
    fn breakpoint_policies() {
        assert!(Breakpoint::Compact.auto_collapse_rail());
        assert!(!Breakpoint::Medium.auto_collapse_rail());
        assert!(!Breakpoint::Wide.auto_collapse_rail());
        assert!(Breakpoint::Compact < Breakpoint::Medium && Breakpoint::Medium < Breakpoint::Wide);
    }

    #[test]
    fn user_choice_overrides_auto_rail_collapse() {
        assert!(!rail_expanded(None, Breakpoint::Compact));
        assert!(rail_expanded(None, Breakpoint::Medium));
        assert!(rail_expanded(Some(true), Breakpoint::Compact));
        assert!(!rail_expanded(Some(false), Breakpoint::Wide));
    }

    #[test]
    fn modal_width_keeps_a_margin_and_a_floor() {
        assert_eq!(modal_width(560.0, 1400.0), 560.0);
        assert_eq!(modal_width(560.0, 500.0), 468.0);
        // Never below the 280px floor while the window allows it…
        assert_eq!(modal_width(560.0, 320.0), 288.0);
        assert_eq!(modal_width(200.0, 1400.0), 280.0);
        // …but never wider than the window minus its margin.
        assert_eq!(modal_width(560.0, 200.0), 168.0);
        assert_eq!(modal_width(560.0, 0.0), 560.0);
    }

    #[test]
    fn docked_pane_width_falls_back_to_overlay() {
        // Plenty of room: preferred width.
        assert_eq!(docked_pane_width(360.0, 280.0, 1600.0, 244.0), Some(360.0));
        // Shrinks down to the minimum to keep the main column.
        assert_eq!(docked_pane_width(360.0, 280.0, 1000.0, 244.0), Some(336.0));
        // Not even the minimum fits: overlay.
        assert_eq!(docked_pane_width(360.0, 280.0, 900.0, 244.0), None);
    }

    #[test]
    fn right_pane_docks_shrinks_then_floats() {
        assert_eq!(
            right_pane_layout(360.0, 280.0, 1600.0, 244.0),
            (360.0, false)
        );
        assert_eq!(
            right_pane_layout(360.0, 280.0, 1000.0, 244.0),
            (336.0, false)
        );
        // Too narrow to dock: overlay drawer, never wider than the window allows.
        assert_eq!(right_pane_layout(360.0, 280.0, 800.0, 56.0), (324.0, false));
        assert_eq!(right_pane_layout(360.0, 280.0, 700.0, 56.0), (360.0, true));
        assert_eq!(right_pane_layout(600.0, 280.0, 500.0, 56.0), (428.0, true));
        // Unknown viewport (first frame): keep the preference docked.
        assert_eq!(right_pane_layout(360.0, 280.0, 0.0, 56.0), (360.0, false));
    }

    #[test]
    fn list_panes_and_padding_shrink_in_narrow_windows() {
        assert_eq!(list_pane_width(340.0, Breakpoint::Wide), 340.0);
        assert_eq!(list_pane_width(340.0, Breakpoint::Medium), 280.0);
        assert_eq!(list_pane_width(300.0, Breakpoint::Compact), 240.0);
        assert_eq!(list_pane_width(200.0, Breakpoint::Compact), 200.0);
        assert_eq!(page_padding(Breakpoint::Compact), 12.0);
        assert_eq!(page_padding(Breakpoint::Medium), 24.0);
    }

    #[test]
    fn aux_actions_fold_into_overflow_by_breakpoint() {
        assert_eq!(split_aux_actions(4, Breakpoint::Wide), (4, 0));
        assert_eq!(split_aux_actions(4, Breakpoint::Medium), (2, 2));
        assert_eq!(split_aux_actions(4, Breakpoint::Compact), (0, 4));
        assert_eq!(split_aux_actions(1, Breakpoint::Medium), (1, 0));
    }
}
