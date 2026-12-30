//! Narrow SteamSkin navigation hook for Customization -> Themes.
//! Install under the legacy settings host through a path module. The legacy
//! renderer remains responsible for actual display, actions and modal guards.

#[path = "settings_pages.rs"]
mod settings_pages;

use super::BigPicture;
use egui::Id;

pub(super) use settings_pages::{
    RailEntry, RailSlot, fit_launcher_rail_row_height, launcher_rail_entries, layout_launcher_rail_rows,
    layout_rail_rows, rail_entries,
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Parent {
    row_id: Id,
    row_index: Option<usize>,
    scroll_pos: f32,
}

/// Slice has one reachable subpage; an Option is the full reachable stack.
/// Do not install a second focus owner alongside the earlier M5 leaf proposal.
#[derive(Default)]
pub(super) struct Navigation {
    themes_parent: Option<Parent>,
    post_transition_focus: Option<(Id, Option<usize>)>,
}

impl Navigation {
    pub(super) fn is_open(&self) -> bool {
        self.themes_parent.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.themes_parent = None;
        self.post_transition_focus = None;
    }
}

fn stable_row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", super::APPEARANCE, key))
}

fn finite_scroll(scroll: f32) -> f32 {
    if scroll.is_finite() {
        scroll.max(0.0)
    } else {
        0.0
    }
}

pub(super) fn project_real_rows(bp: &BigPicture, rows: Vec<super::Row>) -> Vec<super::Row> {
    settings_pages::project(
        bp.settings.section,
        bp.settings.steam_theme_nav.themes_parent.is_some(),
        rows,
    )
}

/// Runs just before the existing painter begins the next page frame. The old
/// frame's Focus::end can legally reject an ID not registered until this frame.
pub(super) fn apply_transition_focus(bp: &mut BigPicture) {
    if let Some((id, index)) = bp.settings.steam_theme_nav.post_transition_focus.take() {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = index;
    }
}

fn enter_themes(bp: &mut BigPicture) {
    if bp.settings.section != super::APPEARANCE
        || bp.settings.steam_theme_nav.themes_parent.is_some()
    {
        return;
    }
    let scrolled = finite_scroll(bp.scroller("rows").pos);
    bp.settings.steam_theme_nav.themes_parent = Some(Parent {
        row_id: stable_row_id(settings_pages::THEME_ENTRY),
        row_index: bp.settings.last_row_index,
        scroll_pos: scrolled,
    });
    // Default is the first actual setting after the single focusable breadcrumb.
    bp.settings.steam_theme_nav.post_transition_focus =
        Some((stable_row_id(settings_pages::DEFAULT_THEME), Some(1)));
    bp.settings.rows_paused = None;
    let scroller = bp.scroller("rows");
    scroller.pos = 0.0;
    scroller.target = 0.0;
}

/// Pure page navigation. A typed row cannot mutate a theme or preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ThemeIntent {
    Enter,
    Back,
}

impl ThemeIntent {
    pub(super) fn apply(self, bp: &mut BigPicture) {
        match self {
            Self::Enter => enter_themes(bp),
            Self::Back => { close_themes(bp); }
        }
    }
}

/// Returns true only when consuming an active Themes navigation layer.
/// Host Back must call after any modal cancellation and before leaving Settings.
pub(super) fn close_themes(bp: &mut BigPicture) -> bool {
    if bp.settings.section != super::APPEARANCE {
        return false;
    }
    let Some(parent) = bp.settings.steam_theme_nav.themes_parent.take() else {
        return false;
    };
    bp.settings.steam_theme_nav.post_transition_focus = Some((parent.row_id, parent.row_index));
    // Parent scroll was already chosen; do not auto-reveal on a passive repaint.
    // The next real navigation still follows/clamps through the legacy scroller.
    bp.settings.rows_paused = Some(parent.row_id);
    let scroller = bp.scroller("rows");
    scroller.pos = parent.scroll_pos;
    scroller.target = parent.scroll_pos;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_scroll_accepts_only_finite_nonnegative_offsets() {
        assert_eq!(finite_scroll(42.5), 42.5);
        for bad in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(finite_scroll(bad), 0.0);
        }
    }
}
