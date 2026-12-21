//! Window-width breakpoints and small pure layout helpers shared by every screen.
//!
//! The root `render` stores the current viewport width in
//! [`SameAppView::viewport_width`](super::SameAppView); render functions read it through
//! [`SameAppView::breakpoint`](super::SameAppView::breakpoint) so they do not need a
//! `Window` parameter. All decisions live in pure functions so they can be unit-tested.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Context, MouseButton, MouseDownEvent};

use crate::theme::accent;

/// Width below which the layout is [`Breakpoint::Compact`].
pub(super) const COMPACT_MAX_WIDTH: f32 = 960.0;
/// Width from which the layout is [`Breakpoint::Wide`].
pub(super) const WIDE_MIN_WIDTH: f32 = 1280.0;
/// Width of a collapsed sidebar / Board rail (icon rail).
pub(super) const RAIL_COLLAPSED_WIDTH: f32 = 56.0;
/// Default width of the expanded left sidebar / Board left rail.
pub(super) const LEFT_SIDEBAR_DEFAULT_WIDTH: f32 = 272.0;
/// Minimum width of the expanded left sidebar / Board left rail.
pub(super) const LEFT_SIDEBAR_MIN_WIDTH: f32 = 200.0;
/// Maximum width of the expanded left sidebar / Board left rail.
pub(super) const LEFT_SIDEBAR_MAX_WIDTH: f32 = 480.0;
/// Default width of the right sidebar (chat right panel / Board right pane).
pub(super) const RIGHT_SIDEBAR_DEFAULT_WIDTH: f32 = 360.0;
/// Minimum width of the right sidebar (chat right panel / Board right pane).
pub(super) const RIGHT_SIDEBAR_MIN_WIDTH: f32 = 280.0;
/// Maximum width of the right sidebar (chat right panel / Board right pane).
pub(super) const RIGHT_SIDEBAR_MAX_WIDTH: f32 = 720.0;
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

/// Which sidebar edge is currently being drag-resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarSide {
    Left,
    Right,
}

/// Active drag state for resizing either the left or right sidebar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SidebarResizeDrag {
    pub side: SidebarSide,
    pub start_x: f32,
    pub start_width: f32,
}

impl SidebarResizeDrag {
    /// Computes the clamped sidebar width for the current pointer X coordinate.
    /// When `viewport > 0`, left sidebar drags are also bounded so the main column
    /// (and an open right pane, if `right_pane_open`) retain their minimum widths.
    pub(super) fn resized_width(self, current_x: f32, viewport: f32, right_pane_open: bool) -> f32 {
        match self.side {
            SidebarSide::Left => {
                let raw = self.start_width + (current_x - self.start_x);
                clamp_left_sidebar_width_for_viewport(raw, viewport, right_pane_open)
            }
            SidebarSide::Right => {
                clamp_right_sidebar_width(self.start_width + (self.start_x - current_x))
            }
        }
    }
}

/// Clamps a left sidebar width to `[LEFT_SIDEBAR_MIN_WIDTH, LEFT_SIDEBAR_MAX_WIDTH]`.
/// Non-finite values fall back to [`LEFT_SIDEBAR_DEFAULT_WIDTH`].
pub(super) fn clamp_left_sidebar_width(w: f32) -> f32 {
    if !w.is_finite() {
        return LEFT_SIDEBAR_DEFAULT_WIDTH;
    }
    w.clamp(LEFT_SIDEBAR_MIN_WIDTH, LEFT_SIDEBAR_MAX_WIDTH)
}

/// Clamps a left sidebar width against both the static `[min, max]` bounds and the
/// current viewport so dragging the left sidebar wider does not push an open right
/// pane into overlay mode.
pub(super) fn clamp_left_sidebar_width_for_viewport(
    w: f32,
    viewport: f32,
    right_pane_open: bool,
) -> f32 {
    let clamped = clamp_left_sidebar_width(w);
    if !viewport.is_finite() || viewport <= 0.0 {
        return clamped;
    }
    let reserved_right = if right_pane_open {
        RIGHT_SIDEBAR_MIN_WIDTH
    } else {
        0.0
    };
    let max_for_viewport = (viewport - MAIN_MIN_WIDTH - reserved_right)
        .max(LEFT_SIDEBAR_MIN_WIDTH)
        .min(LEFT_SIDEBAR_MAX_WIDTH);
    clamped.min(max_for_viewport)
}

/// Resolves a persisted left sidebar width from `AppConfig`.
pub(super) fn resolve_left_sidebar_width(saved: Option<f32>) -> f32 {
    saved
        .map(clamp_left_sidebar_width)
        .unwrap_or(LEFT_SIDEBAR_DEFAULT_WIDTH)
}

/// Resolves a persisted right sidebar width from `AppConfig`.
pub(super) fn resolve_right_sidebar_width(saved: Option<f32>) -> f32 {
    saved
        .map(clamp_right_sidebar_width)
        .unwrap_or(RIGHT_SIDEBAR_DEFAULT_WIDTH)
}

/// Clamps a right sidebar width to `[RIGHT_SIDEBAR_MIN_WIDTH, RIGHT_SIDEBAR_MAX_WIDTH]`.
/// Non-finite values fall back to [`RIGHT_SIDEBAR_DEFAULT_WIDTH`].
pub(super) fn clamp_right_sidebar_width(w: f32) -> f32 {
    if !w.is_finite() {
        return RIGHT_SIDEBAR_DEFAULT_WIDTH;
    }
    w.clamp(RIGHT_SIDEBAR_MIN_WIDTH, RIGHT_SIDEBAR_MAX_WIDTH)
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

    /// Current width of the chat left sidebar (expanded or collapsed icon rail).
    pub(super) fn chat_sidebar_width(&self) -> f32 {
        if self.sidebar_expanded() {
            self.left_sidebar_width
        } else {
            RAIL_COLLAPSED_WIDTH
        }
    }

    /// `(width, as_overlay)` of the chat right panel for the current window.
    pub(super) fn chat_right_panel_layout(&self) -> (f32, bool) {
        right_pane_layout(
            self.right_sidebar_width,
            RIGHT_SIDEBAR_MIN_WIDTH,
            self.viewport_width,
            self.chat_sidebar_width(),
        )
    }

    /// Begins drag-resizing the left or right sidebar.
    pub(super) fn start_sidebar_resize(&mut self, side: SidebarSide, start_x: f32) {
        let start_width = match side {
            SidebarSide::Left => self.left_sidebar_width,
            SidebarSide::Right => self.right_sidebar_width,
        };
        self.active_sidebar_resize = Some(SidebarResizeDrag {
            side,
            start_x,
            start_width,
        });
    }

    /// Updates the active sidebar width while dragging. Returns `true` if a drag is active.
    pub(super) fn update_sidebar_resize(&mut self, current_x: f32) -> bool {
        let Some(drag) = self.active_sidebar_resize else {
            return false;
        };
        let right_pane_open = match &self.active_view {
            super::MainView::Extension(_) => self
                .active_extension_view()
                .is_some_and(|(ext, view)| ext.view_right_pane_open(self, view)),
            super::MainView::Chat => self.show_right_panel,
            super::MainView::Settings | super::MainView::WasmExtension { .. } => false,
        };
        let next = drag.resized_width(current_x, self.viewport_width, right_pane_open);
        match drag.side {
            SidebarSide::Left => self.left_sidebar_width = next,
            SidebarSide::Right => self.right_sidebar_width = next,
        }
        true
    }

    /// Ends the active sidebar drag and persists the updated width to `AppConfig`
    /// only if the width actually changed.
    pub(super) fn finish_sidebar_resize(&mut self) -> bool {
        let Some(drag) = self.active_sidebar_resize.take() else {
            return false;
        };
        let current = match drag.side {
            SidebarSide::Left => self.left_sidebar_width,
            SidebarSide::Right => self.right_sidebar_width,
        };
        if (current - drag.start_width).abs() > f32::EPSILON {
            match drag.side {
                SidebarSide::Left => {
                    self.config.left_sidebar_width = Some(self.left_sidebar_width);
                }
                SidebarSide::Right => {
                    self.config.right_sidebar_width = Some(self.right_sidebar_width);
                }
            }
            self.save_config();
        }
        true
    }

    /// Shared vertical resize handle placed on the inner edge of a left or right sidebar.
    /// The parent sidebar container must be `.relative()`.
    pub(super) fn render_sidebar_resize_handle(
        &self,
        id: &'static str,
        side: SidebarSide,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let handle = div()
            .id(id)
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(6.0))
            .cursor_col_resize()
            .hover(|s| s.bg(accent().opacity(0.35)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.start_sidebar_resize(side, f32::from(ev.position.x));
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        match side {
            SidebarSide::Left => handle.right(px(-3.0)).into_any_element(),
            SidebarSide::Right => handle.left(px(-3.0)).into_any_element(),
        }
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

    #[test]
    fn sidebar_widths_clamp_and_handle_non_finite() {
        assert_eq!(clamp_left_sidebar_width(50.0), LEFT_SIDEBAR_MIN_WIDTH);
        assert_eq!(clamp_left_sidebar_width(900.0), LEFT_SIDEBAR_MAX_WIDTH);
        assert_eq!(clamp_left_sidebar_width(300.0), 300.0);
        assert_eq!(
            clamp_left_sidebar_width(f32::NAN),
            LEFT_SIDEBAR_DEFAULT_WIDTH
        );
        assert_eq!(
            clamp_left_sidebar_width(f32::INFINITY),
            LEFT_SIDEBAR_DEFAULT_WIDTH
        );

        assert_eq!(clamp_right_sidebar_width(10.0), RIGHT_SIDEBAR_MIN_WIDTH);
        assert_eq!(clamp_right_sidebar_width(5000.0), RIGHT_SIDEBAR_MAX_WIDTH);
        assert_eq!(clamp_right_sidebar_width(400.0), 400.0);
        assert_eq!(
            clamp_right_sidebar_width(f32::NAN),
            RIGHT_SIDEBAR_DEFAULT_WIDTH
        );
    }

    #[test]
    fn sidebar_resize_drag_direction_and_bounds() {
        let left = SidebarResizeDrag {
            side: SidebarSide::Left,
            start_x: 272.0,
            start_width: 272.0,
        };
        assert_eq!(left.resized_width(322.0, 1600.0, true), 322.0);
        assert_eq!(
            left.resized_width(0.0, 1600.0, true),
            LEFT_SIDEBAR_MIN_WIDTH
        );
        assert_eq!(
            left.resized_width(1000.0, 1600.0, true),
            LEFT_SIDEBAR_MAX_WIDTH
        );
        // Viewport-aware cap: 1100 - 420 (main) - 280 (right min) = 400.
        assert_eq!(left.resized_width(1000.0, 1100.0, true), 400.0);
        // With right pane closed, full max width fits in 1100px.
        assert_eq!(
            left.resized_width(1000.0, 1100.0, false),
            LEFT_SIDEBAR_MAX_WIDTH
        );

        let right = SidebarResizeDrag {
            side: SidebarSide::Right,
            start_x: 1000.0,
            start_width: 360.0,
        };
        assert_eq!(right.resized_width(950.0, 1600.0, true), 410.0);
        assert_eq!(
            right.resized_width(1200.0, 1600.0, true),
            RIGHT_SIDEBAR_MIN_WIDTH
        );
        assert_eq!(
            right.resized_width(0.0, 1600.0, true),
            RIGHT_SIDEBAR_MAX_WIDTH
        );
    }

    #[test]
    fn resolve_saved_sidebar_widths_handles_defaults_and_out_of_range() {
        assert_eq!(resolve_left_sidebar_width(None), LEFT_SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(resolve_left_sidebar_width(Some(320.0)), 320.0);
        assert_eq!(
            resolve_left_sidebar_width(Some(9999.0)),
            LEFT_SIDEBAR_MAX_WIDTH
        );
        assert_eq!(
            resolve_left_sidebar_width(Some(f32::NAN)),
            LEFT_SIDEBAR_DEFAULT_WIDTH
        );

        assert_eq!(
            resolve_right_sidebar_width(None),
            RIGHT_SIDEBAR_DEFAULT_WIDTH
        );
        assert_eq!(resolve_right_sidebar_width(Some(420.0)), 420.0);
        assert_eq!(
            resolve_right_sidebar_width(Some(10.0)),
            RIGHT_SIDEBAR_MIN_WIDTH
        );
        assert_eq!(
            resolve_right_sidebar_width(Some(f32::INFINITY)),
            RIGHT_SIDEBAR_DEFAULT_WIDTH
        );
    }
}
