//! Geometry and focus arbitration from the M4 right QAM shell (10e5ecb6).
//! The host retains the tab enum, visible/Decky selection, per-tab focus
//! storage, banner/layout painting, and page/action dispatch.

use egui::{Id, Rect, Ui, pos2};

use super::super::super::focus::{Dir, Focus, Place};
use super::super::super::steam_skin::SpMetrics;
use super::super::{chrome, primitives};

/// Empirical `348px` QAM drawer geometry (`[48px Inner-Left Rail | 300px Content Pane]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QamLayout {
    /// Scrim area: the screen strip the drawer may occupy, already clamped
    /// between the global chrome bars (zero duplicate footer inside).
    pub bounds: Rect,
    pub panel_rect: Rect,
    pub rail_rect: Rect,
    pub divider_x: f32,
    pub content_pane: Rect,
    pub header_rect: Rect,
    /// Scrolling body viewport: content pane below the `64px` header,
    /// extending to the panel bottom (no embedded footer reserved).
    pub viewport: Rect,
}

/// Hitbox for one vertical `64px` (min `48px`) rail icon slot on the inner-left edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QamRailSlot<T> {
    pub tab: T,
    pub rect: Rect,
}

/// Compute strictly `348px` (`48px` inner-left rail + `300px` right content
/// pane) QAM layout clamped cleanly between the `40px` Top Bar and `40px`
/// Bottom Action Bar (zero duplicate footer).
///
/// - Launcher (`is_ingame_drawer == false`): `screen` is the launcher
///   `drawer_screen` (full top, ending above the global footer), so the
///   panel occupies `screen.top() + header_h .. screen.bottom()`.
/// - In-game (`is_ingame_drawer == true`): `screen` is the full game
///   surface, so the panel occupies
///   `screen.top() + header_h .. screen.bottom() - footer_h`, leaving the bottom
///   strip to the single global `chrome::draw_footer_bar`.
///
/// `extent` is the slide-in fraction (`0` = fully off the right edge,
/// `1` = flush); the panel keeps its full `348px * scale` width (clamped
/// to `90%` of the screen width, rail/content shrinking proportionally)
/// at every extent.
pub(crate) fn compute_qam_layout(
    screen: Rect,
    scale: f32,
    extent: f32,
    is_ingame_drawer: bool,
) -> QamLayout {
    let s = primitives::sanitize_scale(scale);
    let e = if extent.is_finite() {
        extent.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (top, bottom) = if is_ingame_drawer {
        (
            screen.top() + chrome::header_height(screen, s),
            screen.bottom() - chrome::footer_height(screen, s),
        )
    } else {
        (
            screen.top() + chrome::header_height(screen, s),
            screen.bottom(),
        )
    };
    let bottom = bottom.max(top);
    let bounds = Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), bottom));

    let width = (SpMetrics::QAM_TOTAL_WIDTH * s).min(screen.width().max(0.0) * 0.90);
    let rail_w = width * (SpMetrics::QAM_RAIL_WIDTH / SpMetrics::QAM_TOTAL_WIDTH);
    let panel_rect = Rect::from_min_max(
        pos2(screen.right() - width * e, top),
        pos2(screen.right() - width * e + width, bottom),
    );
    let rail_rect = Rect::from_min_max(
        panel_rect.min,
        pos2(panel_rect.left() + rail_w, panel_rect.bottom()),
    );
    let content_pane =
        Rect::from_min_max(pos2(rail_rect.right(), panel_rect.top()), panel_rect.max);
    let header_h = (SpMetrics::QAM_HEADER_HEIGHT * s).min(content_pane.height().max(0.0));
    let header_rect = Rect::from_min_max(
        content_pane.min,
        pos2(content_pane.right(), content_pane.top() + header_h),
    );
    let viewport = Rect::from_min_max(
        pos2(content_pane.left(), header_rect.bottom()),
        content_pane.max,
    );
    QamLayout {
        bounds,
        panel_rect,
        rail_rect,
        divider_x: rail_rect.right(),
        content_pane,
        header_rect,
        viewport,
    }
}

/// Compute non-overlapping vertical icon slots strictly inside `rail_rect`:
/// `64px * scale` tall each, vertically centered with an optional bottom dock.
/// Short viewports shrink the slots together so that they never overlap or
/// escape the rail.
pub(crate) fn compute_qam_rail_slots<T: Copy>(
    rail_rect: Rect,
    tabs: &[T],
    scale: f32,
    dock_last: bool,
) -> Vec<QamRailSlot<T>> {
    if tabs.is_empty() || !primitives::rect_is_finite(rail_rect) {
        return Vec::new();
    }
    let s = primitives::sanitize_scale(scale);
    let pad = (8.0 * s).min(rail_rect.height() * 0.05);
    let inner_top = rail_rect.top() + pad;
    let inner_bottom = rail_rect.bottom() - pad;
    let usable_h = (inner_bottom - inner_top).max(0.0);
    let slot_h = (SpMetrics::QAM_RAIL_TAB_HEIGHT * s).min(usable_h / tabs.len() as f32);
    let main_count = tabs.len() - usize::from(dock_last);
    let main_height = main_count as f32 * slot_h;
    let main_end = if dock_last { inner_bottom - slot_h } else { inner_bottom };
    // Keep the ordinary stack centered at the same location when Decky is
    // toggled, unless a compact rail needs the available space above its dock.
    let centered_top = rail_rect.center().y - main_height * 0.5;
    let main_top = centered_top.min(main_end - main_height).max(inner_top);
    tabs.iter()
        .enumerate()
        .map(|(i, &tab)| {
            let (top, bottom) = if i == main_count {
                (main_end, inner_bottom)
            } else {
                let top = (main_top + i as f32 * slot_h).min(main_end);
                let bottom = (main_top + (i + 1) as f32 * slot_h).min(main_end);
                (top, bottom)
            };
            QamRailSlot {
                tab,
                rect: Rect::from_min_max(pos2(rail_rect.left(), top), pos2(rail_rect.right(), bottom)),
            }
        })
        .collect()
}

/// Mirrored inner-left rail horizontal D-pad arbitration
/// (`[48px Rail | 300px Content]`):
/// - On rail (`prev_is_rail_tab`): `Dir::Right` requests content entry;
///   `begin_focus` uses the first actual page row, not geometric proximity.
///   `Dir::Left`
///   stays on the rail (`(None, 0, None)`); `Up`/`Down` pass through.
/// - On a steppable slider/choice in the content pane: `Dir::Left`/
///   `Dir::Right` steps the value (`(None, ±1, None)`).
/// - On a non-steppable row in the content pane: `Dir::Left` jumps directly
///   to `active_tab_id` (`(None, 0, Some(active_tab_id))`); `Dir::Right`
///   stays in the pane. An empty pane leaves focus on the rail.
fn resolve_qam_horizontal_nav(
    dir: Option<Dir>,
    prev_focus: Option<Id>,
    prev_is_rail_tab: bool,
    prev_is_steppable: bool,
    active_tab_id: Id,
) -> (Option<Dir>, i32, Option<Id>) {
    if prev_is_rail_tab {
        return match dir {
            Some(Dir::Right) => (Some(Dir::Right), 0, None),
            Some(Dir::Left) => (None, 0, None),
            other => (other, 0, None),
        };
    }
    if prev_is_steppable && prev_focus.is_some() {
        return match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        };
    }
    match dir {
        Some(Dir::Left) => (None, 0, Some(active_tab_id)),
        Some(Dir::Right) => (None, 0, None),
        other => (other, 0, None),
    }
}

/// Values from the caller's actual visible tab set and pending input.
/// The caller still selects the active tab and establishes Decky subpage focus.
pub(crate) struct RailInput<'a> {
    pub visible_tabs: &'a [Id],
    pub active_tab: Id,
    pub decky_subpage: bool,
    pub dir: Option<Dir>,
    pub pressed: bool,
    pub active: bool,
}

pub(crate) struct RailFrame {
    pub previous_focus: Option<Id>,
    pub step: (Option<Id>, i32),
}

/// Invoke once before registering rail/content widgets. Uses the real prior
/// focus data, including the host's steppable marks. Restore the same focus
/// object into its previous section at frame end as before.
pub(crate) fn begin_focus(ui: &Ui, focus: &mut Focus, input: RailInput<'_>) -> RailFrame {
    let previous_focus = focus.current;
    let aurora_close = Id::unique(("bp-qa", "close"));
    let was_rail = previous_focus.is_some_and(|id| input.visible_tabs.contains(&id));
    let steppable = previous_focus.is_some_and(|id| focus.was_steppable(id));
    let dir = input.dir.filter(|_| input.active);
    let entering = !input.decky_subpage && was_rail && dir == Some(Dir::Right);
    let first_page = entering.then(|| focus.first_drawer_page_item()).flatten();
    let (nav, horizontal, direct) = if input.decky_subpage {
        // Keep the special Decky values route; never jump back to an outer tab.
        match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        }
    } else {
        resolve_qam_horizontal_nav(dir, previous_focus, was_rail, steppable, input.active_tab)
    };
    let step = (
        previous_focus.filter(|_| focus.current_place() == Some(Place::Page)),
        horizontal,
    );

    focus.begin_drawer(
        ui,
        if entering { None } else { nav },
        input.active && input.pressed && dir.is_none(),
        |id| {
            // The prior frame may still contain AuroraDefault's Close when
            // changing skins. Never navigate to it in the Steam drawer.
            if id == aurora_close {
                return true;
            }
            let rail = input.visible_tabs.contains(&id);
            if input.decky_subpage {
                rail
            } else if was_rail {
                !rail
            } else {
                rail
            }
        },
        false,
    );
    if let Some(target) = first_page.or_else(|| direct.filter(|id| input.visible_tabs.contains(id))) {
        focus.current = Some(target);
        focus.by_pointer = false;
        focus.moved = true;
    }
    RailFrame {
        previous_focus,
        step,
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};

    use super::*;

    fn keys() -> [Id; 6] {
        [
            Id::unique(("bp-qa-tab", 2usize)), // Notifications
            Id::unique(("bp-qa-tab", 3usize)), // Friends
            Id::unique(("bp-qa-tab", 0usize)), // Quick Settings
            Id::unique(("bp-qa-tab", 1usize)), // Performance
            Id::unique(("bp-qa-tab", "help")),
            Id::unique(("bp-qa-tab", 4usize)), // Decky only where exposed by host
        ]
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Content {
        Empty,
        Button,
        Slider,
        DeckySubpage,
    }

    struct Harness {
        ctx: egui::Context,
        focus: Focus,
        value: i32,
        time: f64,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                focus: Focus::default(),
                value: 5,
                time: 1.0,
            }
        }

        fn frame(
            &mut self,
            tabs: &[Id],
            active_tab: Id,
            mode: Content,
            dir: Option<Dir>,
        ) -> (Option<Id>, i32, Option<Id>) {
            let mut observed = None;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let launcher = Rect::from_min_max(screen.min, pos2(screen.right(), 680.0));
            let layout = compute_qam_layout(launcher, 1.0, 1.0, false);
            let rect = Rect::from_min_size(
                layout.viewport.left_top() + vec2(12.0, 30.0),
                vec2(layout.viewport.width() - 24.0, 48.0),
            );
            let content_id = Id::unique("test-qam-content");
            self.time += 0.1;
            self.ctx
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(self.time),
                        ..Default::default()
                    },
                    |ui| {
                        let frame = begin_focus(
                            ui,
                            &mut self.focus,
                            RailInput {
                                visible_tabs: tabs,
                                active_tab,
                                decky_subpage: mode == Content::DeckySubpage,
                                dir,
                                pressed: false,
                                active: true,
                            },
                        );
                        for slot in compute_qam_rail_slots(layout.rail_rect, tabs, 1.0, false) {
                            let _ = self.focus.item(ui, slot.tab, slot.rect, screen, Place::Bar);
                        }
                        if mode != Content::Empty {
                            let _ = self.focus.item(ui, content_id, rect, screen, Place::Page);
                        }
                        if mode == Content::Slider {
                            self.focus.mark_steppable(content_id);
                            if frame.step.0 == Some(content_id) {
                                self.value = (self.value + frame.step.1).clamp(0, 10);
                            }
                            ui.put(rect, egui::Slider::new(&mut self.value, 0..=10));
                        }
                        let preferred = if mode == Content::DeckySubpage {
                            content_id
                        } else {
                            active_tab
                        };
                        self.focus.end(&[preferred], preferred);
                        observed = Some((self.focus.current, frame.step.1, frame.previous_focus));
                    },
                )
                .textures_delta
                .clear();
            observed.expect("headless QAM rendered")
        }
    }

    #[test]
    fn m4_rail_geometry_uses_48_300_and_visible_stable_ids() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let launcher = Rect::from_min_max(screen.min, pos2(screen.right(), 680.0));
        let layout = compute_qam_layout(launcher, 1.0, 1.0, false);
        assert_eq!(layout.panel_rect.size(), vec2(348.0, 640.0));
        assert_eq!(layout.rail_rect.width(), 48.0);
        assert_eq!(layout.content_pane.width(), 300.0);
        assert_eq!(layout.header_rect.height(), 64.0);
        assert_eq!(layout.rail_rect.right(), layout.content_pane.left());
        let ingame = compute_qam_layout(screen, 1.0, 1.0, true);
        assert_eq!(ingame.panel_rect, layout.panel_rect);
        assert_eq!(ingame.rail_rect.bottom(), 680.0);

        let tabs = keys();
        let visible = compute_qam_rail_slots(layout.rail_rect, &tabs[..5], 1.0, false);
        assert_eq!(
            visible.iter().map(|slot| slot.tab).collect::<Vec<_>>(),
            tabs[..5]
        );
        assert!(
            visible
                .iter()
                .all(|slot| layout.rail_rect.contains_rect(slot.rect))
        );
        assert!(!visible.iter().any(|slot| slot.tab == tabs[5]));
        let dedicated = compute_qam_rail_slots(layout.rail_rect, &tabs, 1.0, true);
        assert_eq!(dedicated.last().unwrap().tab, tabs[5]);
        assert_eq!(dedicated[5].rect.bottom(), layout.rail_rect.bottom() - 8.0);
        assert_eq!(dedicated[4].rect, visible[4].rect);
        for h in [0.0, 48.0, 240.0, 344.0, 640.0] {
            let rail = Rect::from_min_size(pos2(0.0, 40.0), vec2(48.0, h));
            let slots = compute_qam_rail_slots(rail, &tabs, 1.0, true);
            assert!(slots.windows(2).all(|p| p[0].rect.bottom() <= p[1].rect.top() + 0.001));
            assert!(slots.iter().all(|slot| rail.expand(0.001).contains_rect(slot.rect)));
        }
    }

    #[test]
    fn w11_qam_stock_rail_and_title_match_native_positions_at_reference_scale() {
        // Geometry from official Odin F2 captures o-67 through o-72. The
        // measured effective drawer scale is test input, not an app default.
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.90;
        let layout = compute_qam_layout(full, s, 1.0, true);
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() <= 2.0, "{actual} != {expected}");
        };
        close(layout.panel_rect.left(), 1260.0);
        close(layout.rail_rect.right(), 1350.0);
        close(layout.panel_rect.top(), 76.0);
        close(layout.header_rect.bottom(), 197.0);
        let tabs = [0, 1, 2, 3, 4, 5];
        let slots = compute_qam_rail_slots(layout.rail_rect, &tabs, s, false);
        close(slots[0].rect.top(), 177.0);
        close(slots[0].rect.height(), 122.0);
        close(slots[5].rect.bottom(), 906.0);
        assert!((slots[0].rect.top() - layout.rail_rect.top()
            - (layout.rail_rect.bottom() - slots[5].rect.bottom())).abs() < 0.01);
        assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() == pair[1].rect.top()));
    }

    #[test]
    fn w11_qam_compact_rail_keeps_decky_separate_without_displacing_normal_tabs_when_it_fits() {
        let tabs = [0, 1, 2, 3, 4, 5];
        for height in [68.0, 193.0, 351.0, 650.0, 970.0] {
            let rail = Rect::from_min_size(pos2(120.0, 83.0), vec2(72.0, height));
            let slots = compute_qam_rail_slots(rail, &tabs, 1.5, true);
            let ordinary = compute_qam_rail_slots(rail, &tabs[..5], 1.5, false);
            assert!(slots.iter().all(|slot| rail.expand(0.001).contains_rect(slot.rect)));
            assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top()));
            assert_eq!(slots.iter().map(|slot| slot.tab).collect::<Vec<_>>(), tabs);
            assert_eq!(slots[5].rect.bottom(), rail.bottom() - (8.0_f32 * 1.5).min(height * 0.05));
            if ordinary[4].rect.bottom() <= slots[5].rect.top() {
                assert_eq!(&slots[..5], ordinary.as_slice());
            }
        }
    }

    #[test]
    fn m4_rail_actual_focus_frames_keep_normal_empty_and_steppable_routes_distinct() {
        let tabs = keys();
        let active = tabs[2];
        let content = Id::unique("test-qam-content");
        let mut normal = Harness::new();

        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, None),
            (Some(active), 0, None)
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, Some(Dir::Right)),
            (Some(content), 0, Some(active))
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, None),
            (Some(content), 0, Some(content))
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, Some(Dir::Left)),
            (Some(active), 0, Some(content))
        );

        let mut slider = Harness::new();
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, None).0,
            Some(active)
        );
        assert_eq!(
            slider
                .frame(&tabs[..5], active, Content::Slider, Some(Dir::Right))
                .0,
            Some(content)
        );
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, Some(Dir::Left)),
            (Some(content), -1, Some(content))
        );
        assert_eq!(slider.value, 4);
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, Some(Dir::Right)),
            (Some(content), 1, Some(content))
        );
        assert_eq!(slider.value, 5);

        let mut empty = Harness::new();
        assert_eq!(
            empty.frame(&tabs[..5], active, Content::Empty, None).0,
            Some(active)
        );
        assert_eq!(
            empty
                .frame(&tabs[..5], active, Content::Empty, Some(Dir::Right))
                .0,
            Some(active)
        );
        assert_eq!(
            empty
                .frame(&tabs[..5], active, Content::Empty, Some(Dir::Up))
                .0,
            Some(tabs[1])
        );
        assert!(!empty.focus.exists(tabs[5]));
        assert!(!empty.focus.exists(Id::unique(("bp-qa", "close"))));
    }

    #[test]
    fn m4_rail_actual_focus_decky_keeps_legacy_horizontal_step_without_rail_jump() {
        let tabs = keys();
        let active = tabs[5];
        let content = Id::unique("test-qam-content");
        let mut decky = Harness::new();
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, None).0,
            Some(content)
        );
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, Some(Dir::Left)),
            (Some(content), -1, Some(content))
        );
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, Some(Dir::Right)),
            (Some(content), 1, Some(content))
        );
    }
}
