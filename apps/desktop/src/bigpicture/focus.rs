//! Focus for a couch: one thing is always focused, arrows/D-pad move it to
//! the nearest thing in that direction, and a glowing ring follows its bounds.

use egui::{Color32, CornerRadius, Id, Rect, Sense, Stroke, StrokeKind, Ui};
use ui::Theme;

pub(super) mod reader;
pub(crate) use reader::offer_reader_label;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

// A return may observe more than one physically held direction. Keep those
// keyboard directions fenced individually even if another key supplies the
// selected move. The mapped direction also carries the existing controller
// repeat guard when no raw keyboard level exists.
#[derive(Default)]
struct ReturnDirectionFence {
    mapped: Option<Dir>,
    keys: u8,
}

impl ReturnDirectionFence {
    const ALL: [Dir; 4] = [Dir::Up, Dir::Down, Dir::Left, Dir::Right];

    fn bit(dir: Dir) -> u8 {
        match dir {
            Dir::Up => 1,
            Dir::Down => 2,
            Dir::Left => 4,
            Dir::Right => 8,
        }
    }

    fn observe(&mut self, resumed: bool, revealing: bool, replay: bool,
        dir: Option<Dir>, key_held: impl Fn(Dir) -> bool) -> bool
    {
        // A later egui paint of the same frame is not physical neutral.
        // A new ownership boundary may still establish a new return fence.
        if resumed || !replay {
            let held = Self::ALL.into_iter().filter(|&d| key_held(d))
                .fold(0, |mask, d| mask | Self::bit(d));
            if resumed {
                self.mapped = dir.or_else(|| Self::ALL.into_iter().find(|&d| key_held(d)));
                self.keys = held;
            } else {
                self.keys &= held;
                if revealing {
                    self.keys |= held;
                    if dir.is_some() { self.mapped = dir; }
                } else if self.mapped.is_some_and(|d|
                    dir != Some(d) && (dir.is_some() || !key_held(d)))
                {
                    self.mapped = None;
                }
            }
        }
        dir.is_some_and(|d| self.mapped == Some(d) || self.keys & Self::bit(d) != 0)
    }
}

#[cfg(test)]
mod m49c_return_direction_fence {
    use super::*;

    #[test]
    fn same_frame_repaint_is_not_pad_neutral() {
        let mut gate = ReturnDirectionFence::default();
        assert!(gate.observe(true, true, false, Some(Dir::Down), |_| false));
        assert!(!gate.observe(false, false, true, None, |_| false));
        assert!(gate.observe(false, false, false, Some(Dir::Down), |_| false));
        assert!(!gate.observe(false, false, false, None, |_| false));
        assert!(!gate.observe(false, false, false, Some(Dir::Down), |_| false));
    }

    #[test]
    fn both_keys_held_during_return_remain_fenced_individually() {
        let mut gate = ReturnDirectionFence::default();
        let held = |d| matches!(d, Dir::Down | Dir::Right);
        assert!(gate.observe(true, true, false, Some(Dir::Down), held));
        assert!(gate.observe(false, false, false, Some(Dir::Right), held));
        assert!(gate.observe(false, false, false, Some(Dir::Down), held));
        assert!(!gate.observe(false, false, false, None, |d| d == Dir::Down));
        assert!(!gate.observe(false, false, false, Some(Dir::Right), held));
        // A newly pressed Right is legitimate, but the old held Down isn't.
        assert!(gate.observe(false, false, false, Some(Dir::Down), held));
        assert!(!gate.observe(false, false, false, None, |_| false));
        assert!(!gate.observe(false, false, false, Some(Dir::Down), |d| d == Dir::Down));
    }

    #[test]
    fn held_key_not_selected_in_reveal_pass_cannot_escape_later() {
        let mut gate = ReturnDirectionFence::default();
        assert!(gate.observe(true, true, false, Some(Dir::Down), |d| d == Dir::Down));
        assert!(gate.observe(false, true, false, Some(Dir::Down), |d|
            matches!(d, Dir::Down | Dir::Right)));
        assert!(gate.observe(false, false, false, Some(Dir::Right), |d|
            matches!(d, Dir::Down | Dir::Right)));
        assert!(gate.observe(false, false, false, Some(Dir::Down), |d| d == Dir::Down));
    }
}

/// Where an item lives: in the scrolling page or in the fixed bars.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Page,
    Bar,
}

#[derive(Clone, Copy)]
struct Item {
    id: Id,
    rect: Rect,
    place: Place,
    // Prior paint's actual pointer hit intersection, never an offscreen
    // navigation rect. Used only to arbitrate a real same-frame pointer edge.
    pointer_rect: Option<Rect>,
}

// A drawer's projected contact owns the uniquely painted row under its
// actual down edge, not any replacement at the same coordinates. This is
// local to drawer gestures; sliders and ordinary pointer hover keep their
// existing owners. Row admission still checks its stricter business ticket.
#[derive(Clone, Copy, Debug)]
enum DrawerPress {
    NoRow,
    Row { id: Id, rect: Rect, visible: Rect, place: Place },
}
impl DrawerPress {
    fn accepts(self, id: Id, rect: Rect, visible: Rect, place: Place) -> bool {
        matches!(self, Self::Row { id: old, rect: before, visible: hit, place: prior }
            if old == id && before == rect && hit == visible && prior == place)
    }
}

fn unique_registered(items: &[Item], id: Id) -> Option<&Item> {
    let mut matching = items.iter().filter(|item| item.id == id);
    let item = matching.next()?;
    matching.next().is_none().then_some(item)
}

// Speech is stricter than logical D-pad focus: no clipped, disabled,
// duplicate or merely revealed row may be published.
fn reader_visible_registered(items: &[Item], id: Id) -> bool {
    unique_registered(items, id).is_some_and(|item| item.pointer_rect == Some(item.rect))
}
#[test]
fn w50_reader_requires_unique_complete_visible_registration() {
    let id = Id::new("reader-fixture-focus");
    let rect = Rect::from_min_size(egui::pos2(2.0, 3.0), egui::vec2(30.0, 20.0));
    let item = Item { id, rect, place: Place::Page, pointer_rect: Some(rect) };
    assert!(reader_visible_registered(&[item], id));
    assert!(!reader_visible_registered(&[item, item], id));
    assert!(!reader_visible_registered(&[], id));
    assert!(!reader_visible_registered(&[item], Id::new("other")));
    assert!(!reader_visible_registered(&[Item { pointer_rect: None, ..item }], id));
    let clipped = Rect::from_min_max(rect.min, rect.center());
    assert!(!reader_visible_registered(&[Item { pointer_rect: Some(clipped), ..item }], id));
}

pub struct Focus {
    pub current: Option<Id>,
    /// The focus got where it is by the mouse pointing at it (not keys, a
    /// controller or a click). Tabs only switch on a click then.
    pub by_pointer: bool,
    items: Vec<Item>,
    last: Vec<Item>,
    /// Steppable slider/choice item IDs registered this frame (swapped into `last_steppable`).
    steppable: Vec<Id>,
    /// Steppable slider/choice item IDs from the preceding frame.
    last_steppable: Vec<Id>,
    press: bool,
    input_frame: Option<(u64, egui::ViewportId, u64)>,
    // Lens-only witness of the accepted controller/keyboard arbitration.
    // Retain it through action consumption and a retained repeated paint.
    lens_controller_frame: Option<(u64, egui::ViewportId, u64)>,
    registration_pass: Option<(u64, egui::ViewportId, u64)>,
    activation_claimed: bool,
    // One registration only. An opt-in row supplies the full response rectangle
    // of its admitted release, or None to retain geometry without claiming a click.
    next_click_witness: Option<(Id, Option<Rect>)>,
    pointer_return_fence: bool,
    pointer_moved: bool,
    drawer_pointer_blocked: bool,
    // An explicitly retired contact may register geometry for a later new
    // down, but cannot return a Response or a pointer-owned action this frame.
    pointer_registration_only: bool,
    drawer_press: Option<DrawerPress>,
    drawer_owner_retired: bool,
    // A pointer contact crossing an input-owner boundary or competing with
    // the controller is retired through its release; no late click replays.
    pointer_contact_quarantined: bool,
    pointer_quarantine_frame: Option<u64>,
    // A native Touch::Cancel may precede (or follow) its projected primary
    // release. A cancelled contact can never turn into a click/sound.
    cancelled_pointer_release: bool,
    // Physical projected edges, not egui's temporary current-level cache.
    primary_contact_active: bool,
    primary_projection: super::input::PrimaryProjection,
    // First active registration after a covered/changed view is a restore
    // pass, not a navigation/activation pass over yesterday's geometry.
    restoring: bool,
    resume_frame: Option<u64>,
    // A restored offscreen opener must actually be revealed before a later
    // fresh confirm can act on it. This is separate from normal scroll motion.
    restore_reveal: Option<Id>,
    // Direction observed while a restored opener was still being revealed.
    // Native pads already cancel repeats at B until physical neutral; this
    // also fences continuous directional input and raw held keyboard keys.
    restore_directions: ReturnDirectionFence,
    /// The focus moved by D-pad/keys this frame (scroll it into view).
    pub moved: bool,
    pub last_dir: Option<Dir>,
    // Raw pre-step focus survives a tab change or reopen without a previous registration.
    direction_source_id: Option<Id>,
    // The registered source before geometric navigation (which can select chrome).
    direction_source: Option<(Id, Place)>,
    // Scoped to rendering the body of a two-column page, never to overlays/chrome.
    enter_first_page_row: bool,
    ring_target: Option<(Id, Rect, f32, Option<Rect>)>,
    /// No ring this frame (a full-page viewer: a box around the whole page
    /// only gets in the way).
    no_ring: bool,
    /// A move with nowhere to go briefly brightens the ring.
    bump: Option<f64>,
    /// Focus last frame, and when it last changed (for the tile sheen).
    seen: Option<Id>,
    pub changed_at: f64,
    /// When this focus scope was first used.
    opened: f64,
    last_pointer: Option<egui::Pos2>,
    /// True after `pause_frame()` so the next `begin_frame()` keeps `last`
    /// intact instead of overwriting it with the cleared `items` buffer.
    paused: bool,
    /// Smooth 120 Hz focus ring rect glide across distinct focused cards (`Q-P2-1`).
    ring_spring: super::ui_motion::FocusRectSpring,
    /// Last focused item ID tracked by `ring_spring` (same ID snaps 1:1 with scroll).
    ring_spring_id: Option<Id>,
    /// Verbatim `sp.css` 4-stage `.FocusRing` animation state (`ActiveSkin::SteamGameMode` only).
    steam_ring_anim: super::ui_motion::SteamFocusRingAnim,
    /// Last focused item ID tracked by `steam_ring_anim`.
    steam_ring_id: Option<Id>,
}

impl Default for Focus {
    fn default() -> Self {
        Self {
            current: None,
            by_pointer: false,
            items: Vec::new(),
            last: Vec::new(),
            steppable: Vec::new(),
            last_steppable: Vec::new(),
            press: false,
            input_frame: None,
            lens_controller_frame: None,
            registration_pass: None,
            activation_claimed: false,
            next_click_witness: None,
            pointer_return_fence: false,
            pointer_moved: false,
            drawer_pointer_blocked: false,
            pointer_registration_only: false,
            drawer_press: None,
            drawer_owner_retired: false,
            pointer_contact_quarantined: false,
            pointer_quarantine_frame: None,
            cancelled_pointer_release: false,
            primary_contact_active: false,
            primary_projection: Default::default(),
            restoring: false,
            resume_frame: None,
            restore_reveal: None,
            restore_directions: ReturnDirectionFence::default(),
            moved: false,
            last_dir: None,
            direction_source_id: None,
            direction_source: None,
            enter_first_page_row: false,
            ring_target: None,
            no_ring: false,
            bump: None,
            seen: None,
            changed_at: 0.0,
            opened: 0.0,
            last_pointer: None,
            paused: false,
            ring_spring: super::ui_motion::FocusRectSpring::new(),
            ring_spring_id: None,
            steam_ring_anim: super::ui_motion::SteamFocusRingAnim::new(),
            steam_ring_id: None,
        }
    }
}

pub struct Hit {
    pub focused: bool,
    pub activated: bool,
    /// 0..1, eases in and out with focus.
    pub glow: f32,
    pub response: Option<egui::Response>,
}

pub(super) use super::frame_pacer::input_context_id;

// Pointer retirement classification is shared with the actual drawer drag
// reader; no fabricated pointer release or input injection is needed.
// A release-only raw batch can drain an old contact, but cannot arm a click.
pub(super) fn isolated_primary_release(projection: super::input::PrimaryProjection) -> bool {
    projection.up_edge && !projection.down_edge
        && projection.last == Some(false) && !projection.held_after
}

impl Focus {
    /// Start a frame: apply a move using last frame's item positions.
    pub fn begin(&mut self, ui: &Ui, dir: Option<Dir>, press: bool) {
        self.begin_frame(ui, dir, press, |focus, dir, now| focus.step(dir, now));
    }

    /// Drawer rows are registered in reading order. Scrolling moves their
    /// rectangles, so geometry alone cannot identify the previous or next row.
    pub fn begin_drawer(&mut self, ui: &Ui, dir: Option<Dir>, press: bool, skip: impl Fn(Id) -> bool, wrap: bool) {
        self.begin_frame(ui, dir, press, |focus, dir, now| {
            let ordered = focus.last.iter().filter(|item| !skip(item.id)).map(|item| item.id);
            let current = focus.current;
            let next = match dir {
                Dir::Down => drawer_neighbor(ordered, current, wrap),
                Dir::Up => drawer_neighbor(ordered.rev(), current, wrap),
                Dir::Left | Dir::Right => return focus.step(dir, now),
            };
            focus.by_pointer = false;
            if let Some(id) = next.filter(|id| Some(*id) != current) {
                focus.current = Some(id);
                focus.moved = true;
            } else {
                focus.bump = Some(now);
            }
        });
        // Guarantee a valid default focus immediately when drawer items exist so
        // drawers never flash a frame with `current == None`.
        if !self.restoring && self.current.is_none() && !self.last.is_empty() {
            self.current = self
                .last
                .iter()
                .find(|item| !skip(item.id))
                .or_else(|| self.last.first())
                .map(|item| item.id);
            if self.current.is_some() {
                self.by_pointer = false;
            }
        }
    }

    fn begin_frame(&mut self, ui: &Ui, dir: Option<Dir>, press: bool, step: impl FnOnce(&mut Self, Dir, f64)) {
        self.next_click_witness = None;
        self.drawer_press = None;
        self.drawer_owner_retired = false;
        if self.opened == 0.0 {
            self.opened = ui.input(|i| i.time).max(0.001);
        }
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let owner = input_context_id(ctx);
        let viewport = ctx.viewport_id();
        self.registration_pass = Some((owner, viewport, ctx.cumulative_pass_nr()));
        let changed_scope = self.input_frame.is_some_and(|(old, view, _)|
            old != owner || view != viewport);
        // A different surface may reuse the logical opener, but not old hit
        // geometry or its right to act before that opener is visible again.
        let resumed = self.paused || changed_scope;
        if changed_scope {
            self.last.clear();
            self.last_steppable.clear();
            self.discard_ring_visuals();
        }
        if resumed {
            self.resume_frame = Some(frame);
            self.restore_reveal = self.current;
        } else if self.restore_reveal != self.current {
            self.restore_reveal = None;
        }
        self.restoring = self.resume_frame == Some(frame);
        if resumed {
            self.paused = false;
            self.items.clear();
            self.steppable.clear();
        } else {
            std::mem::swap(&mut self.last, &mut self.items);
            self.items.clear();
            std::mem::swap(&mut self.last_steppable, &mut self.steppable);
            self.steppable.clear();
        }
        let replay = self.input_frame == Some((owner, viewport, frame));
        if !replay {
            self.input_frame = Some((owner, viewport, frame));
            self.lens_controller_frame = None;
            self.activation_claimed = false;
        } else {
            // Repeated paint registers geometry, but cannot replay an action.
            self.activation_claimed = true;
        }
        if changed_scope {
            self.pointer_return_fence = true;
            self.cancelled_pointer_release |= self.primary_contact_active;
            self.primary_contact_active = false;
        }
        let pointer_busy = ui.input(|i| i.pointer.primary_down()
            || i.pointer.primary_pressed() || i.pointer.primary_released());
        if self.pointer_return_fence && !pointer_busy {
            self.pointer_return_fence = false;
        }
        let clip = ui.clip_rect();
        let (mut projection, window_live) = ui.input(|i| (
            super::input::primary_projection(&i.raw.events, self.primary_contact_active),
            i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true)
                && !i.raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))),
        ));
        if replay {
            // Do not evaluate the same old wheel/down against its *new*
            // post-batch contact level on a later egui paint pass.
            projection = self.primary_projection;
        } else {
            projection.retired = projection.retired.or_else(||
                (!window_live && (self.primary_contact_active || projection.down_edge || projection.up_edge))
                    .then_some(projection.last.unwrap_or(self.primary_contact_active)));
            // A newly opened popup/returned owner did not observe the old
            // down. An isolated raw up can clear egui state, never activate
            // its first row or let competing A act in the same frame.
            if !self.primary_contact_active && isolated_primary_release(projection) {
                projection.retired = Some(false);
            }
            self.primary_contact_active = projection.held_after;
            self.primary_projection = projection;
        }
        let cancelled_contact = projection.retired;
        let last_edge = projection.last;
        let primary_down_edge = projection.down_edge;
        let primary_up_edge = projection.up_edge;
        let awaiting_cancelled_release = self.cancelled_pointer_release;
        // Only an actual new down may supersede an old cancellation, and a
        // release sharing that frame remains blocked. Never infer a release
        // just from the temporary absence of the synthetic pointer.
        let cancel_blocks_pointer = !window_live || cancelled_contact.is_some()
            || (awaiting_cancelled_release && (!primary_down_edge || primary_up_edge));
        if !replay && let Some(awaiting) = cancelled_contact {
            self.cancelled_pointer_release = awaiting;
        } else if !replay && awaiting_cancelled_release {
            // A lone fresh down starts a new contact. A mixed down/up batch
            // is still suppressed and any final down must be drained.
            if window_live && primary_down_edge && !primary_up_edge && !replay {
                self.cancelled_pointer_release = false;
                // A distinct new down supersedes a cancelled, missing old up.
                self.pointer_contact_quarantined = false;
            } else if let Some(last) = last_edge {
                self.cancelled_pointer_release = last;
            }
        }
        // Keep a directional controller move authoritative and retire its competing
        // contact. With confirm alone, a genuine hit may own the frame instead.
        let pointer_owns = dir.is_none() && !replay && !self.restoring
            && !self.pointer_return_fence && !self.pointer_contact_quarantined
            && !cancel_blocks_pointer && self.pointer_quarantine_frame != Some(frame)
            && ui.is_enabled() && ui.is_visible()
            && ui.input(|i| i.events.iter().any(|event| match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, .. } =>
                    clip.contains(*pos) && self.last.iter().any(|item|
                        item.pointer_rect.is_some_and(|hit| hit.contains(*pos))),
                _ => false,
            }));
        // Register the actual logical opener before moving or confirming a
        // guessed replacement, including while its row is still clipped.
        let unpainted_return = resumed && self.current.is_some()
            && !self.last.iter().any(|item| Some(item.id) == self.current);
        let controller_owned = window_live && !replay && !pointer_owns && !unpainted_return && !self.restoring;
        // A returned logical opener must be painted in the live viewport
        // before direction can leave it, just as before A can activate it.
        // Do not treat a repeat gap on a physically held keyboard key as a
        // fresh direction. Native pad B already retires its physical repeats.
        let key_held = |direction| {
            use egui::Key;
            let (arrow, letter) = match direction {
                Dir::Up => (Key::ArrowUp, Key::W),
                Dir::Down => (Key::ArrowDown, Key::S),
                Dir::Left => (Key::ArrowLeft, Key::A),
                Dir::Right => (Key::ArrowRight, Key::D),
            };
            ui.input(|i| i.key_down(arrow) || i.key_down(letter))
        };
        let repeat_return = self.restore_directions.observe(resumed,
            self.restoring || self.restore_reveal.is_some(), replay, dir, key_held);
        // Ordinary scrolling has neither a reveal nor a return repeat fence.
        let dir = if controller_owned && self.restore_reveal.is_none() && !repeat_return { dir } else { None };
        let press = controller_owned && press && !self.activation_claimed && self.restore_reveal.is_none();
        self.press = press;
        self.moved = unpainted_return;
        self.last_dir = dir;
        self.enter_first_page_row = false;
        self.direction_source_id = dir.and_then(|_| self.current);
        self.direction_source = self.direction_source_id
            .and_then(|id| self.last.iter().find(|item| item.id == id))
            .map(|item| (item.id, item.place));
        self.ring_target = None;
        self.no_ring = false;
        let now = ui.input(|i| i.time);
        // The mouse takes focus only when it really moves (not when a page
        // scrolls under it, nor right as the screen opens).
        // The first position seen is just where the cursor already was (the
        // window appeared under it): only a move after that counts.
        let (pos, contact_down, contact_edge) = ui.input(|i| (
            i.pointer.latest_pos(), i.pointer.any_down(),
            i.pointer.any_pressed() || i.pointer.any_released(),
        ));
        let gamepad_input = dir.is_some() || press;
        let competing_contact = gamepad_input && (contact_down || contact_edge);
        // The old up still belongs to the retired owner on this entire frame.
        // Once delivered, however, it must not demand an extra empty frame
        // before a distinct new primary down can start on the current row.
        let drained_pointer = window_live && !contact_down && isolated_primary_release(projection);
        // Fence a covered or competing contact through its release, without
        // discarding a neutral restore pass's real hit geometry.
        let ordinary_quarantine = self.restoring || self.pointer_contact_quarantined || competing_contact
            || self.pointer_return_fence;
        let block_pointer = ordinary_quarantine || cancel_blocks_pointer
            || self.pointer_quarantine_frame == Some(frame);
        // Cancellation has its own release fence; do not also latch an
        // ordinary contact quarantine that would swallow the next fresh down.
        self.pointer_contact_quarantined = ordinary_quarantine && !cancel_blocks_pointer
            && (contact_down || self.primary_contact_active);
        self.pointer_quarantine_frame = block_pointer.then_some(frame);
        let prior_registration = !self.drawer_pointer_blocked || self.pointer_registration_only;
        self.drawer_pointer_blocked = replay || self.pointer_return_fence || cancel_blocks_pointer
            || (block_pointer && (contact_down || contact_edge));
        // Egui replaces its hit registry at every pass, including a discarded
        // paint. Keep the final active pass's real clipped geometry registered
        // for the next fresh contact, but never expose a Response on replay.
        // Explicit suppression/cover by a different owner is still binding.
        self.pointer_registration_only = !self.paused && ui.is_enabled() && ui.is_visible()
            && if replay {
                prior_registration && !self.pointer_return_fence && !self.pointer_contact_quarantined
                    && (!self.restoring || (!contact_down && !contact_edge) || drained_pointer)
            } else {
                (!ordinary_quarantine && !self.restoring && cancel_blocks_pointer)
                    || (block_pointer && drained_pointer && !self.pointer_contact_quarantined)
            };
        if !replay && drained_pointer {
            // The frame stamp and blocked Response remain binding even if
            // egui performs another paint pass for this release.
            self.pointer_return_fence = false;
        }
        if block_pointer && (contact_down || contact_edge || cancelled_contact.is_some() || primary_up_edge) {
            // PointerGone can erase egui's current down/edge cache on this
            // very frame; its retired contact still cannot lend a confirm.
            self.press = false;
        }
        // A genuine direction or confirm that survived the contact fence is
        // still its controller's modality after item()/take_press() consumes it.
        if !replay && ui.is_enabled() && ui.is_visible() && (dir.is_some() || self.press) {
            self.lens_controller_frame = self.input_frame;
        }
        // Movement under a covered parent becomes the new baseline, never a
        // reason to steal its restored controller focus.
        self.pointer_moved = !resumed && !changed_scope && !replay
            && !block_pointer && !self.drawer_pointer_blocked && !gamepad_input
            && matches!((self.last_pointer, pos), (Some(a), Some(b)) if (a - b).length() > 1.0)
            && now - self.opened > 0.6;
        self.last_pointer = pos;
        if gamepad_input || self.restoring {
            self.by_pointer = false;
        }
        if let Some(d) = dir {
            step(self, d, now);
            if self.restore_reveal != self.current { self.restore_reveal = None; }
        }
        if self.current != self.seen {
            self.seen = self.current;
            self.changed_at = now;
        }
    }

    /// Freeze focus state while an overlay drawer owns input: clears transient
    /// input and the current frame's item buffer without discarding `current` or `last`.
    pub fn pause_frame(&mut self) {
        self.registration_pass = None;
        self.lens_controller_frame = None;
        self.drawer_press = None;
        // Only the transition from an active pass may publish its geometry.
        // A disabled background is still painted on successive overlay frames;
        // its partial registrations must never replace the last active history.
        if !self.paused && !self.items.is_empty() {
            std::mem::swap(&mut self.last, &mut self.items);
        }
        self.items.clear();
        if !self.paused && !self.steppable.is_empty() {
            std::mem::swap(&mut self.last_steppable, &mut self.steppable);
        }
        self.steppable.clear();
        // Visibility boundaries keep the logical focus but must not resume a partly
        // elapsed ring or glide from underneath a drawer after it is dismissed.
        self.discard_ring_visuals();
        self.paused = true;
        self.restoring = false;
        self.restore_directions = ReturnDirectionFence::default();
        self.cancelled_pointer_release |= self.primary_contact_active;
        self.primary_contact_active = false;
        self.pointer_contact_quarantined = true;
        self.drawer_pointer_blocked = true;
        self.pointer_registration_only = false;
        self.pointer_return_fence = true;
        self.press = false;
        self.moved = false;
        self.last_dir = None;
        self.direction_source_id = None;
        self.direction_source = None;
        self.enter_first_page_row = false;
        self.pointer_moved = false;
        self.ring_target = None;
        self.no_ring = false;
    }

    /// A page visit is not an overlay pause: neither old page geometry nor
    /// unconsumed input may enter the destination. Keep logical Back memory.
    pub(super) fn clear_page_geometry(&mut self) {
        self.pause_frame();
        self.last.clear();
        self.last_steppable.clear();
        self.by_pointer = false;
        self.moved = self.current.is_some();
    }

    fn discard_ring_visuals(&mut self) {
        self.bump = None;
        self.ring_spring.reset();
        self.ring_spring_id = None;
        self.steam_ring_id = None;
        self.steam_ring_anim = Default::default();
    }

    fn step(&mut self, dir: Dir, now: f64) {
        self.by_pointer = false;
        // No geometry on a fresh visit yet: preserve restored logical focus.
        if self.last.is_empty() {
            return;
        }
        let Some(from) = self.current.and_then(|c| self.last.iter().find(|i| i.id == c)).copied() else {
            self.current = self
                .last
                .iter()
                .find(|i| i.place == Place::Page)
                .or_else(|| self.last.first())
                .map(|i| i.id);
            self.moved = self.current.is_some();
            return;
        };
        match nearest(&self.last, from, dir) {
            Some(id) => {
                self.current = Some(id);
                self.moved = true;
            }
            None => self.bump = Some(now),
        }
    }

    /// Shortest series of actual D-pad moves in the isolated keyboard test.
    /// Use the same neighbor rules as step() without forcing a focus change.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn demo_direction(&self, target: Id, caps: &[(Id, Rect)]) -> Option<Dir> {
        use std::collections::{HashSet, VecDeque};
        let from = self.current?;
        let mut seen = HashSet::with_capacity(self.items.len());
        seen.insert(from);
        let mut queue = VecDeque::with_capacity(self.items.len());
        queue.push_back((from, None));
        while let Some((id, first)) = queue.pop_front() {
            if id == target { return first; }
            let item = self.items.iter().find(|i| i.id == id).copied()?;
            for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                // Probe actual keyboard row wraps before generic chip-strip navigation.
                let next = super::osk::keyboard_neighbor(caps, Some(id), dir, nearest(&self.items, item, dir));
                if let Some(next) = next && seen.insert(next) {
                    queue.push_back((next, first.or(Some(dir))));
                }
            }
        }
        None
    }

    fn drawer_press_at(&self, point: egui::Pos2) -> DrawerPress {
        let mut hits = self.last.iter().filter_map(|item|
            item.pointer_rect.filter(|r| r.contains(point)).map(|hit| (item, hit)));
        let Some((item, visible)) = hits.next() else { return DrawerPress::NoRow };
        if hits.next().is_some() { return DrawerPress::NoRow; }
        DrawerPress::Row { id: item.id, rect: item.rect, visible, place: item.place }
    }

    fn bind_drawer_press(&mut self, binding: DrawerPress) {
        self.drawer_press = Some(binding);
        // A still-pending touch is not pointer hover. Crossing a row boundary
        // by a few slow points before the drag threshold cannot steal focus.
        self.pointer_moved = false;
    }

    /// The owner list alone may suppress pointer hits after a drag. Keep
    /// row registration and real controller A release independent.
    pub(super) fn suppress_drawer_pointer(&mut self) {
        self.drawer_pointer_blocked = true;
        self.pointer_registration_only = false;
        self.pointer_moved = false;
    }

    /// The active list changed, or its native pointer was cancelled. Retire
    /// this frame's pointer actions while keeping the real new geometry for
    /// the next egui hit test. Never override suppression by another owner.
    pub(super) fn retire_drawer_pointer_for_repaint(&mut self) {
        self.drawer_owner_retired = true;
        self.drawer_press = None;
        self.register_retired_drawer_geometry();
    }

    fn register_retired_drawer_geometry(&mut self) {
        if !self.drawer_pointer_blocked && !self.paused && !self.restoring
            && !self.pointer_return_fence && !self.pointer_contact_quarantined
        {
            self.pointer_registration_only = true;
        }
        self.drawer_pointer_blocked = true;
        self.pointer_moved = false;
    }

    /// Pure geometry for reading stops/cropped links. Keep the whole D-pad
    /// order without exposing a pointer widget or animating every hidden id.
    /// A focused/entering stop still runs the normal reveal and press fences.
    pub(super) fn passive_page_geometry(&mut self, ui: &Ui, stops: impl Iterator<Item = (Id, Rect)>) {
        for (id, rect) in stops {
            if !rect.is_positive() || !rect_is_finite(rect) { continue; }
            if self.current == Some(id) || self.enter_first_page_row {
                if self.current == Some(id) { self.take_press(); }
                if self.item(ui, id, rect, Rect::NOTHING, Place::Page).focused { self.hide_ring(); }
            } else {
                self.items.push(Item { id, rect, place: Place::Page, pointer_rect: None });
            }
        }
    }

    /// Limit only the next matching row painter's *pointer click*, not its
    /// registration, fresh hover, or physical controller arbitration.
    pub(super) fn witness_next_pointer_click(&mut self, id: Id, released_rect: Option<Rect>) {
        self.next_click_witness = Some((id, released_rect));
    }

    /// Register a focusable item. `clip` is the visible area (mouse only
    /// reaches what's visible; the D-pad reaches everything).
    pub fn item(&mut self, ui: &Ui, id: Id, rect: Rect, clip: Rect, place: Place) -> Hit {
        self.item_impl(ui, id, rect, clip, place, false)
    }

    /// Opt-in for the actual flat Power Cancel row. Egui may assign a short
    /// release outside the widget to its original down ID. Only a current,
    /// unretired projected primary up within the whole painted row may
    /// claim that pointer action; normal controller confirmation is separate.
    pub(super) fn item_with_terminal_up(&mut self, ui: &Ui, id: Id, rect: Rect, clip: Rect, place: Place) -> Hit {
        self.item_impl(ui, id, rect, clip, place, true)
    }

    fn projected_terminal_up(&self, ui: &Ui) -> Option<egui::Pos2> {
        let ctx = ui.ctx();
        if self.input_frame != Some((input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr()))
            || self.primary_projection.retired.is_some()
            || !self.primary_projection.up_edge || self.primary_projection.last != Some(false)
            || self.primary_projection.held_after
        {
            return None;
        }
        // Use the physical projected button edge, not latest_pos (which may
        // change after release or become None after native Touch End/Gone).
        // Ambiguous multiple releases cannot donate a different contact's up.
        ui.input(|i| {
            let mut ups = i.raw.events.iter().filter_map(|event| match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => Some(*pos),
                _ => None,
            });
            let pos = ups.next()?;
            (ups.next().is_none() && pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
        })
    }

    fn item_impl(&mut self, ui: &Ui, id: Id, rect: Rect, clip: Rect, place: Place, require_terminal_up: bool) -> Hit {
        let click_witness = self.next_click_witness.take().filter(|(key, _)| *key == id);
        let valid = rect.is_positive() && rect_is_finite(rect);
        if !self.paused && place == Place::Page && self.enter_first_page_row && valid {
            self.enter_first_page_row = false;
            self.redirect_direction(id);
        }
        let mut activated = false;
        let visible = rect.intersect(clip).intersect(ui.clip_rect());
        let visible_hit = valid && visible.is_positive() && rect_is_finite(visible);
        if valid {
            let pointer_rect = (visible_hit && !self.paused && ui.is_visible()
                && ui.is_enabled()).then_some(visible);
            self.items.push(Item { id, rect, place, pointer_rect });
        }
        // Egui resolves a new down against the preceding pass's widgets.
        // Keeping a live cancelled/retired row registered (without focus or
        // an exposed Response) prevents swallowing the next independent tap.
        if visible_hit && !self.paused && self.pointer_registration_only
            && ui.is_visible() && ui.is_enabled()
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true)
                && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
        {
            let _ = ui.interact(visible, id, Sense::CLICK);
        }
        let response = (visible_hit && !self.paused && !self.drawer_pointer_blocked)
            .then(|| ui.interact(visible, id, Sense::click()))
            // Still register actual geometry for the next independent down,
            // but never expose an old contact to a replacement/moved row.
            .filter(|_| self.drawer_press.is_none_or(|press| press.accepts(id, rect, visible, place)))
            .filter(|r| !require_terminal_up || !r.clicked()
                || (visible == rect && self.projected_terminal_up(ui).is_some_and(|pos| visible.contains(pos))))
            // Always register true geometry, but never expose a second actionable
            // click or drag response after an action is claimed in this owner.
            .filter(|r| !self.activation_claimed
                || !(r.clicked() || r.is_pointer_button_down_on() || r.dragged()));
        if let Some(r) = &response {
            // Keep the actual Response even on a rejected up: it still proves
            // this pass's new geometry for an independent down next frame.
            let stale_click = r.clicked() && click_witness.is_some_and(|(_, allowed)|
                allowed != Some(r.rect) || r.interact_rect != r.rect || !r.enabled());
            if !stale_click && !self.activation_claimed && r.hovered() && self.pointer_moved && self.current != Some(id) {
                self.current = Some(id);
                self.by_pointer = true;
            }
            if !stale_click && !self.activation_claimed && r.clicked() {
                self.current = Some(id);
                self.by_pointer = false;
                self.press = false;
                self.activation_claimed = true;
                activated = true;
                super::nav_sound::play_generic_focus_confirm(ui.ctx());
            }
        }
        let focused = valid && self.current == Some(id);
        // Ordinary scrolling keeps the Q-P1-4 logical-focus contract; the
        // first visible registration of a restored opener only reveals it.
        if focused && !self.paused && self.restore_reveal == Some(id) {
            if visible_hit && ui.is_enabled() && ui.is_visible() {
                self.restore_reveal = None;
            } else {
                self.moved = true;
            }
        }
        if self.current == Some(id) && self.press {
            self.press = false;
            if focused && !self.activation_claimed && !self.paused && !self.restoring
                && ui.is_enabled() && ui.is_visible() {
                self.activation_claimed = true;
                activated = true;
                if !visible_hit {
                    self.moved = true;
                }
            }
        }
        let reduced_motion = super::paint::is_reduced_motion_ctx(ui.ctx());
        let ppp = ui.ctx().pixels_per_point();
        let glow_outset = if valid {
            (rect.width().max(rect.height())
                * ((super::ui_motion::CARD_SCALE_FOCUSED - 1.0) * 0.5))
                .max(4.0)
                + if ppp.is_finite() && ppp > 0.0 { 3.0 / ppp } else { f32::NAN }
        } else {
            0.0
        };
        let can_animate_glow = !reduced_motion
            && !self.paused
            && ui.is_visible()
            && valid
            && super::ui_motion::focus_motion_may_reach_clip(
                rect,
                None,
                clip.intersect(ui.clip_rect()),
                glow_outset,
            );
        let glow = if can_animate_glow {
            ui.ctx().animate_bool_with_time(id.with("bp-focus"), focused, 0.18)
        } else if focused {
            1.0
        } else {
            0.0
        };
        if focused && !self.paused {
            self.ring_target = Some((id, rect, 0.0, None));
        }
        reader::offer_accessibility(ui.ctx(), id, focused && !self.paused && visible_hit
            && visible == rect && ui.is_visible() && ui.is_enabled());
        Hit { focused, activated, glow, response }
    }

    /// Ring around a different shape than the item (a grown tile, a pill).
    /// Hide the ring this frame.
    pub fn hide_ring(&mut self) {
        self.no_ring = true;
    }

    pub fn ring_around(&mut self, rect: Rect, radius: f32) {
        self.ring_target = self.current.map(|id| (id, rect, radius, None));
    }

    /// Ring around a shape clipped to a specific scroll/drawer container.
    pub fn ring_around_clipped(&mut self, rect: Rect, radius: f32, clip: Rect) {
        self.ring_target = self.current.map(|id| (id, rect, radius, Some(clip)));
    }

    /// Mark `id` as a horizontally steppable control (slider / stepped choice)
    /// during the current frame so 2D drawers can preserve D-pad Left/Right
    /// stepping on it while routing Left/Right on non-steppable rows to side rails.
    pub fn mark_steppable(&mut self, id: Id) {
        if !self.steppable.contains(&id) {
            self.steppable.push(id);
        }
    }

    /// Returns `true` if `id` was registered as a steppable slider/choice on the
    /// immediately preceding frame (call before `begin` / `begin_drawer`).
    pub fn was_steppable(&self, id: Id) -> bool {
        if self.paused {
            self.last_steppable.contains(&id)
        } else {
            self.steppable.contains(&id)
        }
    }

    /// First real scrollable row in the preceding drawer frame, in reading
    /// order. Fixed rail/header/banner buttons are not page entry targets.
    pub(super) fn first_drawer_page_item(&self) -> Option<Id> {
        let previous = if self.paused { &self.last } else { &self.items };
        previous.iter().find(|item| item.place == Place::Page).map(|item| item.id)
    }

    /// Query before begin_drawer: Page owners only, never fixed banner controls.
    pub(super) fn preferred_drawer_page_item(&self, preferred: &[Id]) -> Option<Id> {
        let previous = if self.paused { &self.last } else { &self.items };
        preferred.iter().copied()
            .find(|id| previous.iter().any(|item| item.id == *id && item.place == Place::Page))
            .or_else(|| self.first_drawer_page_item())
    }

    /// A Right press can precede the first page registration by one frame.
    /// Resolve against the current Page rows, never the pinned game's View button.
    pub(super) fn end_drawer_entry(&mut self, preferred: &[Id], rail: Id) -> bool {
        let target = preferred.iter().copied()
            .find(|id| self.items.iter().any(|item| item.id == *id && item.place == Place::Page))
            .or_else(|| self.items.iter().find(|item| item.place == Place::Page).map(|item| item.id));
        if let Some(target) = target {
            self.current = None;
            self.moved = true;
            self.end(&[target], rail)
        } else {
            self.end(&[rail], rail)
        }
    }

    pub(super) fn direction_source_id(&self) -> Option<Id> {
        self.direction_source_id
    }

    pub(super) fn direction_source(&self) -> Option<(Id, Place)> {
        self.direction_source
    }

    /// Choose a semantic destination rather than the tentative geometry hit.
    /// Mark the move even if the geometric step could not find a neighbour:
    /// the host follows moved Page items into the viewport.
    pub(super) fn redirect_direction(&mut self, id: Id) {
        self.current = Some(id);
        self.by_pointer = false;
        self.moved = true;
        self.bump = None;
        self.no_ring = false;
    }

    /// Only the properties body's registration pass is armed; an empty body
    /// leaves focus on its real rail tab rather than inventing a control.
    pub(super) fn set_first_page_entry(&mut self, enter: bool) {
        self.enter_first_page_row = enter;
    }

    /// Transfer the pending A/Enter to an overlapping input owner exactly once.
    pub(crate) fn take_press(&mut self) -> bool {
        let press = std::mem::take(&mut self.press) && !self.activation_claimed;
        if press { self.activation_claimed = true; }
        press
    }

    /// Inspect the same one-shot press that item() consumes. Pointer clicks
    /// also activate an item but must not perform a controller column transfer.
    pub(super) fn controller_press_on(&self, id: Id) -> bool {
        self.press && !self.activation_claimed && !self.paused && !self.restoring
            && self.restore_reveal != Some(id) && !self.by_pointer && self.current == Some(id)
    }

    /// Hold the body-entry hint while a secondary heading action registers.
    pub(super) fn take_first_page_entry(&mut self) -> bool {
        std::mem::take(&mut self.enter_first_page_row)
    }

    /// A two-column form may have a wide informational gap between controls.
    /// If geometry crossed the gutter, retry the same move within the body.
    pub(super) fn keep_page_vertical(&mut self, id: Id, dir: Dir) {
        if !matches!(dir, Dir::Up | Dir::Down) { return; }
        if let Some(target) = self.current.and_then(|id| self.last.iter().find(|it| it.id == id))
            && target.place == Place::Bar
            && let Some(from) = self.last.iter().copied().find(|it| it.id == id && it.place == Place::Page)
        {
            self.redirect_direction(nearest_scoped(&self.last, from, dir, true).unwrap_or(id));
        }
    }

    /// General Properties is a single-column form. Actual registration order,
    /// not global geometric distance or the visible clip, defines Up/Down.
    /// Offscreen Page rows remain reachable and the host reveals them.
    pub(super) fn keep_general_page_vertical(&mut self, id: Id, dir: Dir) {
        if !matches!(dir, Dir::Up | Dir::Down) { return; }
        let mut rows = Vec::new();
        for item in &self.last {
            if item.place == Place::Page && item.rect.is_positive()
                && rect_is_finite(item.rect) && !rows.contains(&item.id)
            {
                rows.push(item.id);
            }
        }
        let Some(index) = rows.iter().position(|&row| row == id) else { return; };
        let target = match dir {
            Dir::Up => index.checked_sub(1).and_then(|i| rows.get(i)).copied(),
            Dir::Down => rows.get(index + 1).copied(),
            _ => None,
        }.unwrap_or(id);
        if self.current != Some(target) || target != id {
            self.redirect_direction(target);
        }
    }

    pub(super) fn direction_source_steppable(&self, id: Id) -> bool {
        self.last_steppable.contains(&id)
    }

    pub fn exists(&self, id: Id) -> bool {
        self.items.iter().any(|i| i.id == id)
    }

    /// End a frame: if the focused thing is gone, smoothly snap to the nearest
    /// surviving neighbor in the same scene, else focus the first of `first`
    /// that exists, else nearest same-place fallback, else the first page item,
    /// else `last`, else anything. Returns true if focus was newly assigned (so
    /// callers can reveal it).
    pub fn end(&mut self, first: &[Id], last: Id) -> bool {
        // End of a covered paint is not an active focus reconciliation.
        // In particular, it cannot overwrite the opener with a hidden fallback.
        if self.paused { return false; }
        if self.current.is_some_and(|c| self.exists(c)) {
            return false;
        }
        let prev = self.current.and_then(|c| self.last.iter().find(|i| i.id == c).copied());
        let same_scene = prev.is_some_and(|p| {
            self.items
                .iter()
                .any(|it| it.place == p.place && self.last.iter().any(|old| old.id == it.id))
        });
        let next = same_scene
            .then(|| prev.and_then(|p| nearest_neighbor(&self.items, p)))
            .flatten()
            .or_else(|| first.iter().copied().find(|f| self.exists(*f)))
            .or_else(|| prev.and_then(|p| nearest_neighbor(&self.items, p)))
            .or_else(|| self.items.iter().find(|i| i.place == Place::Page).map(|i| i.id))
            .or_else(|| Some(last).filter(|l| self.exists(*l)))
            .or_else(|| self.items.first().map(|i| i.id));
        let changed = next != self.current;
        // The old target was absent in this pass; a remaining edge belongs to
        // that old target, never to a fallback selected by reconciliation.
        self.press = false;
        if self.restoring || self.restore_reveal.is_some() { self.restore_reveal = next; }
        self.current = next;
        if changed && self.current.is_some() {
            self.by_pointer = false;
        }
        self.ring_target = None;
        changed && self.current.is_some()
    }

    pub fn current_place(&self) -> Option<Place> {
        let id = self.current?;
        self.items.iter().find(|item| item.id == id).map(|item| item.place)
    }

    /// The focused item's rect and place this frame.
    pub fn focused(&self) -> Option<(Rect, Place)> {
        let c = self.current?;
        self.items.iter().find(|i| i.id == c).map(|i| (i.rect, i.place))
    }

    fn registration_is_current(&self, ctx: &egui::Context) -> bool {
        !self.paused
            && self.registration_pass == Some((input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_pass_nr()))
    }

    /// The final focus must be registered in this actual paint pass and
    /// fully inside its enabled visible clip. Repeated IDs are ambiguous.
    pub(super) fn reader_visible_focus(&self, ctx: &egui::Context) -> Option<Id> {
        if !self.registration_is_current(ctx) {
            return None;
        }
        let id = self.current?;
        reader_visible_registered(&self.items, id).then_some(id)
    }

    /// Read the already arbitrated input source, not raw edges or an old
    /// direction. A discarded/repeated pass may register fresh current geometry.
    pub(super) fn lens_controller_owned(&self, ctx: &egui::Context) -> bool {
        self.registration_is_current(ctx)
            && self.lens_controller_frame == Some((input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr()))
    }

    /// Unlike speech, the lens can anchor to the actual painted intersection
    /// of a clipped row, but not to disabled, duplicate or stale geometry.
    pub(super) fn magnifier_focus_rect(&self, ctx: &egui::Context) -> Option<Rect> {
        if !self.registration_is_current(ctx) {
            return None;
        }
        unique_registered(&self.items, self.current?)?.pointer_rect
    }

    /// Paint the ring around the current visual bounds, clipped to its region.
    /// Static while idle to save CPU/battery; animates briefly on edge bump or focus change.
    pub fn paint_ring(&mut self, ui: &Ui, t: &Theme, s: f32, radius: f32, page_clip: Rect) {
        if self.paused || self.no_ring {
            self.discard_ring_visuals();
            return;
        }
        let Some((bounds, place)) = self.focused() else {
            self.discard_ring_visuals();
            return;
        };
        let (_, target_rect, r_override, clip_override) = self
            .ring_target
            .filter(|(id, _, _, _)| Some(*id) == self.current)
            .unwrap_or((Id::NULL, bounds, 0.0, None));
        let reduced_motion = super::paint::is_reduced_motion_ctx(ui.ctx());
        let rect = if reduced_motion {
            self.ring_spring_id = self.current;
            self.ring_spring.snap_to(target_rect);
            target_rect
        } else {
            if self.ring_spring_id == self.current {
                // Scroll or reflow moves the geometry, not the focus identity.
                self.ring_spring.track_current_target(target_rect);
            } else {
                self.ring_spring_id = self.current;
                self.ring_spring.set_target(target_rect, false);
            }
            let (stable_dt, unstable_dt) = ui.input(|i| (i.stable_dt, i.unstable_dt));
            let advanced = self.ring_spring.advance_frame(stable_dt, unstable_dt, false).unwrap_or(target_rect);
            advanced
        };
        let radius = if r_override > 0.0 { r_override } else { radius };
        let p = match (clip_override, place) {
            (Some(c), _) => ui.painter().with_clip_rect(c),
            (None, Place::Page) => ui.painter().with_clip_rect(page_clip),
            (None, Place::Bar) => ui.painter().clone(),
        };
        let steam = super::paint::is_steam_skin_ctx(ui.ctx());
        // Bound the outer stroke and the local tessellation fringe, not just
        // the row bounds. Never infer cover from alpha, input focus, or
        // another layer's presence: a translucent layer can leave ink visible.
        let stroke_extent = if steam {
            (24.0 + super::steam_skin::SpMetrics::FOCUS_RING_OFFSET)
                * super::steam_ui::primitives::sanitize_scale(s)
        } else {
            20.0 * s.abs()
        };
        let ppp = ui.ctx().pixels_per_point();
        let can_wake = ui.is_visible() && super::ui_motion::focus_motion_may_reach_clip(
            rect,
            self.ring_spring.target(),
            p.clip_rect(),
            stroke_extent + if ppp.is_finite() && ppp > 0.0 { 3.0 / ppp } else { f32::NAN },
        );
        if can_wake && self.ring_spring.is_animating() {
            ui.ctx().request_repaint();
        }
        if steam {
            if reduced_motion {
                self.bump = None;
            }
            let dt = if self.steam_ring_id != self.current {
                self.steam_ring_id = self.current;
                self.steam_ring_anim.trigger(reduced_motion);
                // Advance one clamped frame so fade-in outline is visible on the trigger frame
                // without attributing any prior idle gap to the new target.
                ui.input(|i| i.stable_dt)
            } else {
                // egui substitutes predicted_dt after delayed (non-immediate) redraws.
                // Count the actual pulse interval; advance() still bounds sleep/wake gaps at 50 ms.
                ui.input(|i| i.unstable_dt)
            };
            let sample = self.steam_ring_anim.advance(dt, reduced_motion);
            if can_wake {
                match self.steam_ring_anim.next_repaint_delay() {
                    Some(delay) if delay.is_zero() => ui.ctx().request_repaint(),
                    Some(delay) => ui.ctx().request_repaint_after(delay),
                    None => {}
                }
            }
            super::paint::steam_focus_ring_animated(&p, rect, radius, s, sample);
            return;
        }
        if self.steam_ring_id.take().is_some() {
            // A later switch back starts a fresh Steam focus animation, not the
            // remaining pulse from an earlier skin. Leave Aurora's spring alone.
            self.steam_ring_anim = Default::default();
        }
        let now = ui.input(|i| i.time);
        let mut pulse = 0.25f32;
        if !reduced_motion {
            if now - self.changed_at < 0.22 {
                let e = ((now - self.changed_at) / 0.22) as f32;
                pulse = pulse.max(0.25 + 0.55 * (e * std::f32::consts::PI).sin());
                if can_wake { ui.ctx().request_repaint(); }
            }
            if let Some(at) = self.bump {
                let elapsed = ((now - at) / 0.25) as f32;
                if elapsed >= 1.0 {
                    self.bump = None;
                } else {
                    pulse = pulse.max((elapsed * std::f32::consts::PI).sin());
                    if can_wake { ui.ctx().request_repaint(); }
                }
            }
        } else {
            self.bump = None;
        }
        // Soft outer glow, wider and fainter outward.
        for i in 1..=5 {
            let grow = i as f32 * 3.0 * s + pulse * 2.0 * s;
            let a = (0.16 - i as f32 * 0.025).max(0.0) * (0.75 + 0.25 * pulse);
            p.rect_stroke(rect.expand(grow), CornerRadius::same((radius + grow).min(255.0) as u8), Stroke::new(3.0 * s, t.accent.gamma_multiply(a)), StrokeKind::Outside);
        }
        let ring_color = ui::widgets::mix(t.accent, Color32::WHITE, 0.25 + 0.2 * pulse);
        p.rect_stroke(rect.expand(2.0 * s), CornerRadius::same((radius + 2.0 * s).min(255.0) as u8), Stroke::new(3.5 * s, ring_color), StrokeKind::Outside);
    }
}

fn drawer_neighbor(mut items: impl Iterator<Item = Id>, current: Option<Id>, wrap: bool) -> Option<Id> {
    let first = items.next()?;
    if current == Some(first) || items.by_ref().any(|id| Some(id) == current) {
        items.next().or_else(|| wrap.then_some(first))
    } else {
        Some(first)
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

/// Nearest item in `items` sharing `from.place` by squared center distance.
fn nearest_neighbor(items: &[Item], from: Item) -> Option<Id> {
    if !rect_is_finite(from.rect) {
        return None;
    }
    let pc = from.rect.center();
    let mut best: Option<(f32, Id)> = None;
    for it in items {
        if it.place != from.place || !rect_is_finite(it.rect) {
            continue;
        }
        let rc = it.rect.center();
        let dx = rc.x - pc.x;
        let dy = rc.y - pc.y;
        let dist_sq = dx * dx + dy * dy;
        if best.is_none_or(|(b, _)| dist_sq < b) {
            best = Some((dist_sq, it.id));
        }
    }
    best.map(|(_, id)| id)
}

/// The best item in `dir` from `from`: close along the way, and lined up
/// across it (items in the same row or column win over diagonal ones).
fn nearest(items: &[Item], from: Item, dir: Dir) -> Option<Id> {
    nearest_scoped(items, from, dir, false)
}

// Only Properties retries vertical moves with this filter; ordinary steps,
// including all horizontal fallback paths, retain the unrestricted geometry.
fn nearest_scoped(items: &[Item], from: Item, dir: Dir, same_place_vertical: bool) -> Option<Id> {
    debug_assert!(!same_place_vertical || matches!(dir, Dir::Up | Dir::Down));
    if !rect_is_finite(from.rect) {
        return None;
    }
    let from_rect = from.rect;
    let c = from_rect.center();
    let mut best: Option<(f32, Id)> = None;
    for it in items {
        if it.id == from.id || (same_place_vertical && it.place != from.place) {
            continue;
        }
        let r = it.rect;
        if !rect_is_finite(r) || !r.is_positive() {
            continue;
        }
        let rc = r.center();
        // Gap along the move, and how far off-line across it.
        let (ahead, gap, off, off_center) = match dir {
            Dir::Down => (rc.y > c.y + 1.0 && r.bottom() > from_rect.bottom() - 1.0, r.top() - from_rect.bottom(), span_gap(from_rect.x_range(), r.x_range()), (rc.x - c.x).abs()),
            Dir::Up => (rc.y < c.y - 1.0 && r.top() < from_rect.top() + 1.0, from_rect.top() - r.bottom(), span_gap(from_rect.x_range(), r.x_range()), (rc.x - c.x).abs()),
            Dir::Right => (rc.x > c.x + 1.0 && r.right() > from_rect.right() - 1.0, r.left() - from_rect.right(), span_gap(from_rect.y_range(), r.y_range()), (rc.y - c.y).abs()),
            Dir::Left => (rc.x < c.x - 1.0 && r.left() < from_rect.left() + 1.0, from_rect.left() - r.right(), span_gap(from_rect.y_range(), r.y_range()), (rc.y - c.y).abs()),
        };
        // Sideways moves stay in the row: the end of a shelf stops there
        // instead of jumping to a shelf above or below.
        if !ahead || (matches!(dir, Dir::Left | Dir::Right) && off > 0.0) {
            continue;
        }
        let score = gap.max(0.0) + off * 4.0 + off_center * 0.05;
        if best.is_none_or(|(b, _)| score < b) {
            best = Some((score, it.id));
        }
    }
    if best.is_some() || matches!(dir, Dir::Up | Dir::Down) {
        return best.map(|b| b.1);
    }

    // Fallback 1 (cross-zone nearest-Y): e.g., Steam QAM right icon rail (`Place::Bar`)
    // <-> content pane (`Place::Page`) when the pane is shorter than the rail.
    let mut cross_best: Option<(f32, Id)> = None;
    for it in items {
        if it.id == from.id || it.place == from.place {
            continue;
        }
        let r = it.rect;
        if !rect_is_finite(r) || !r.is_positive() {
            continue;
        }
        let rc = r.center();
        let (ahead, gap, off, off_center) = match dir {
            Dir::Right => (rc.x > c.x + 1.0 && r.right() > from_rect.right() - 1.0, r.left() - from_rect.right(), span_gap(from_rect.y_range(), r.y_range()), (rc.y - c.y).abs()),
            Dir::Left => (rc.x < c.x - 1.0 && r.left() < from_rect.left() + 1.0, from_rect.left() - r.right(), span_gap(from_rect.y_range(), r.y_range()), (rc.y - c.y).abs()),
            Dir::Up | Dir::Down => continue,
        };
        if !ahead || gap < -2.0 {
            continue;
        }
        // Global controls above the page are not side rails. Same-row, vertical and tab-rail navigation remain available.
        if from.place == Place::Page && r.bottom() < from_rect.top() && super::is_bar_id(it.id) && !super::is_tab_id(it.id) { continue; }
        let score = off + gap.max(0.0) * 0.25 + off_center * 0.05;
        if cross_best.is_none_or(|(b, _)| score < b) {
            cross_best = Some((score, it.id));
        }
    }
    if let Some((_, id)) = cross_best {
        return Some(id);
    }

    // Fallback 2 (multi-row compact chip-strip horizontal wrap): tightly spaced
    // chip rows (`height <= 52`, row gap `<= 20`) wrap smoothly in reading order
    // without breaking boundary clamping on larger card grids or game shelves.
    const CHIP_MAX_HEIGHT: f32 = 52.0;
    const CHIP_MAX_ROW_GAP: f32 = 20.0;
    if from_rect.height() <= CHIP_MAX_HEIGHT {
        let mut chip_best: Option<((f32, f32), Id)> = None;
        for it in items {
            if it.id == from.id || it.place != from.place {
                continue;
            }
            let r = it.rect;
            if !rect_is_finite(r) || !r.is_positive() || r.height() > CHIP_MAX_HEIGHT {
                continue;
            }
            let key = match dir {
                Dir::Right => {
                    let vgap = r.top() - from_rect.bottom();
                    if (-2.0..=CHIP_MAX_ROW_GAP).contains(&vgap) {
                        Some((vgap.max(0.0), r.left()))
                    } else {
                        None
                    }
                }
                Dir::Left => {
                    let vgap = from_rect.top() - r.bottom();
                    if (-2.0..=CHIP_MAX_ROW_GAP).contains(&vgap) {
                        Some((vgap.max(0.0), -r.right()))
                    } else {
                        None
                    }
                }
                Dir::Up | Dir::Down => None,
            };
            if let Some(k) = key && chip_best.is_none_or(|(b, _)| k < b) {
                chip_best = Some((k, it.id));
            }
        }
        if let Some((_, id)) = chip_best {
            return Some(id);
        }
    }

    None
}

/// Distance between two ranges, 0 when they overlap.
fn span_gap(a: egui::Rangef, b: egui::Rangef) -> f32 {
    if a.max < b.min {
        b.min - a.max
    } else if b.max < a.min {
        a.min - b.max
    } else {
        0.0
    }
}

// Native Wayland touch projects one primary pointer. Recognize those
// edges only inside the Steam drawer, not globally (Slider/OSK stay owners).
#[derive(Clone, Copy, Debug)]
struct DrawerContact {
    origin: egui::Pos2,
    last: egui::Pos2,
    bounds: Rect,
    axis: Option<bool>, // true vertical, false horizontal
}

#[derive(Default, Clone, Copy, Debug)]
struct DrawerPointerDrag {
    contact: Option<DrawerContact>,
    drain_release: bool,
    cancelled_release: bool,
}

#[derive(Default, Clone, Copy, Debug)]
struct DrawerDragSample {
    blocked: bool,
    cancelled_only: bool,
    started: bool,
    origin: Option<egui::Pos2>,
    ended: bool,
    // Hold the actual visible position through the later wheel/follow/step
    // in the same drawer pass, including release.
    hold_visible: bool,
    controller_won: bool,
    horizontal: bool,
    scroll: f32,
}

impl DrawerPointerDrag {
    // Momentum before an independent down may be old. A momentum event
    // following the owned up in this same raw batch instead invalidates
    // that release, just as momentum during the held contact does.
    fn momentum_after_release(events: &[egui::Event], bounds: Rect, mut owned: bool) -> bool {
        use egui::{Event, MouseWheelSource, PointerButton};
        let mut released = false;
        for event in events {
            match *event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                    owned = bounds.is_positive() && bounds.contains(pos);
                    released = false;
                }
                Event::PointerButton { button: PointerButton::Primary, pressed: false, .. } if owned => {
                    owned = false;
                    released = true;
                }
                Event::MouseWheel { source: MouseWheelSource::Momentum, delta, .. }
                    if released && delta.x.is_finite() && delta.y.is_finite()
                        && (delta.x != 0.0 || delta.y != 0.0) => return true,
                _ => {}
            }
        }
        false
    }

    fn update(&mut self, events: &[egui::Event], bounds: Rect, active: bool) -> DrawerDragSample {
        let mut out = DrawerDragSample::default();
        // Resolve a Cancel before any motion or release in the batch. In
        // particular release-then-Cancel must not manufacture an extra drain.
        let projection = super::input::primary_projection(events,
            self.contact.is_some() || self.drain_release || self.cancelled_release);
        if let Some(awaiting) = projection.retired {
            self.contact = None;
            self.cancelled_release = awaiting;
            if projection.last == Some(false) { self.drain_release = false; }
            return DrawerDragSample { blocked: true, cancelled_only: active && !self.drain_release,
                hold_visible: active, ..out };
        }
        if active && Self::momentum_after_release(events, bounds, self.contact.is_some()) {
            self.contact = None;
            self.cancelled_release = projection.last.unwrap_or(false);
            self.drain_release = false;
            return DrawerDragSample { blocked: true, cancelled_only: true, ended: true,
                hold_visible: true, ..out };
        }
        if !active {
            // A covered owner may still receive delivered pointer edges.
            // Keep its actual down retired through the later up, never
            // start a contact from an inactive pane or clear it on silence.
            let previous = self.contact.take().is_some() || self.drain_release || self.cancelled_release;
            self.cancelled_release = projection.last.unwrap_or(previous);
            self.drain_release = false;
            return DrawerDragSample { blocked: previous || projection.down_edge || projection.up_edge,
                ..out };
        }
        if self.cancelled_release {
            let last = projection.last;
            if active && last == Some(true) && !projection.up_edge {
                // A genuine separate down may supersede a missing projected up.
                self.cancelled_release = false;
            } else {
                if let Some(last) = last { self.cancelled_release = last; }
                if last == Some(false) { self.drain_release = false; }
                return DrawerDragSample { blocked: true, cancelled_only: active && !self.drain_release,
                    ended: last == Some(false), hold_visible: active, ..out };
            }
        }
        if self.contact.is_some_and(|c| c.bounds != bounds) {
            self.contact = None;
            self.drain_release = false;
            self.cancelled_release = projection.last.unwrap_or(true);
            return DrawerDragSample { blocked: true, cancelled_only: true,
                ended: projection.last == Some(false), hold_visible: active, ..out };
        }
        out.blocked = self.drain_release || self.contact.is_some_and(|c| c.axis.is_some());
        out.hold_visible = self.contact.is_some() || self.drain_release;
        let mut native_end = false;
        for event in events {
            use egui::{Event, PointerButton};
            match *event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                    native_end = false;
                    if self.contact.is_some() {
                        self.contact = None;
                        self.drain_release = true;
                        out.blocked = true;
                    } else {
                        self.drain_release = false;
                        if active && bounds.is_positive() && bounds.contains(pos) {
                            self.contact = Some(DrawerContact { origin: pos, last: pos, bounds, axis: None });
                            out.started = true;
                            out.origin = Some(pos);
                            out.hold_visible = true;
                        }
                    }
                }
                Event::PointerMoved(pos) => {
                    if let Some(contact) = &mut self.contact {
                        Self::motion(contact, pos, &mut out);
                    }
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    if let Some(mut contact) = self.contact.take() {
                        Self::motion(&mut contact, pos, &mut out);
                        out.ended = true;
                    }
                    out.ended |= self.drain_release;
                    out.blocked |= std::mem::take(&mut self.drain_release);
                }
                Event::Touch { phase: egui::TouchPhase::End, .. } => native_end = true,
                // The native End can be followed by Gone before its primary
                // up in the same batch; the genuine up still owns resolution.
                Event::PointerGone if native_end && projection.up_edge => {}
                Event::PointerGone | Event::WindowFocused(false) => {
                    if self.contact.take().is_some() {
                        self.drain_release = true;
                        out.blocked = true;
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn motion(contact: &mut DrawerContact, pos: egui::Pos2, out: &mut DrawerDragSample) {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            contact.axis = Some(false);
            out.blocked = true;
            return;
        }
        let displacement = pos - contact.origin;
        let mut last_y = contact.last.y;
        if contact.axis.is_none() && displacement.x.abs().max(displacement.y.abs()) >= 8.0 {
            contact.axis = Some(displacement.y.abs() >= displacement.x.abs());
            last_y = contact.origin.y;
        }
        if let Some(vertical) = contact.axis {
            out.blocked = true;
            if vertical {
                out.scroll += last_y - pos.y;
            } else { out.horizontal = true; }
        }
        contact.last = pos;
    }
}

// The native root/Running Controls host owns only wheel samples that belong
// to the same visible aperture and measured rows. egui's smoothed wheel is
// viewport-wide and can carry an event-free tail into a different drawer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DrawerWheelLayout {
    clip: Rect,
    height: f32,
    scale: f32,
    measured_rows: u64,
}

#[derive(Default, Clone, Copy, Debug)]
struct DrawerWheelAnchor {
    stamp: Option<(u64, egui::ViewportId, u64, DrawerWheelLayout)>,
    last_trackpad: Option<f64>,
    queued: bool,
}

impl DrawerWheelAnchor {
    fn retire(&mut self) -> bool {
        self.last_trackpad = None;
        std::mem::take(&mut self.queued)
    }

    fn wheel_y(
        &mut self,
        stamp: (u64, egui::ViewportId, u64, DrawerWheelLayout),
        now: f64,
        blocked: bool,
        pointed: bool,
        events: &[egui::Event],
        options: egui::InputOptions,
        page_height: f32,
    ) -> (f32, bool) {
        use egui::{Event, MouseWheelSource, MouseWheelUnit, TouchPhase};
        let same_frame = self.stamp.is_some_and(|old|
            (old.0, old.1, old.2) == (stamp.0, stamp.1, stamp.2));
        let continuous = self.stamp.is_some_and(|old|
            (old.0, old.1, old.3) == (stamp.0, stamp.1, stamp.3)
                && (same_frame || stamp.2.checked_sub(old.2) == Some(1)));
        let blocked = blocked || !now.is_finite();
        let rebase = (!continuous || blocked) && self.retire();
        self.stamp = Some(stamp);
        if blocked || !pointed {
            self.last_trackpad = None;
            return (0.0, rebase);
        }
        // Do not reread this viewport frame on an egui retry or on mount.
        // A freshly entered drawer cannot attribute earlier raw input to
        // its own painted aperture.
        if same_frame || !continuous {
            return (0.0, rebase);
        }
        let mut wheel = 0.0;
        for event in events {
            let Event::MouseWheel { unit, delta, phase, source, modifiers } = *event else { continue };
            if phase == TouchPhase::Cancel {
                self.last_trackpad = None;
                continue;
            }
            if modifiers.matches_any(options.zoom_modifier) { continue; }
            let momentum = source == MouseWheelSource::Momentum;
            if momentum && !self.last_trackpad.is_some_and(|old| (0.0..=0.15).contains(&(now - old))) {
                self.last_trackpad = None;
                continue;
            }
            if phase == TouchPhase::End {
                if momentum { self.last_trackpad = None; }
                continue;
            }
            let horizontal = modifiers.matches_any(options.horizontal_scroll_modifier);
            let vertical = modifiers.matches_any(options.vertical_scroll_modifier);
            if horizontal && !vertical { continue; }
            let y = if vertical && !horizontal { delta.x + delta.y } else { delta.y };
            let points = y * match unit {
                MouseWheelUnit::Point => 1.0,
                MouseWheelUnit::Line => options.line_scroll_speed,
                MouseWheelUnit::Page => page_height,
            };
            if points.is_finite() && (wheel + points).is_finite() {
                wheel += points;
                if momentum || source == MouseWheelSource::Trackpad {
                    if now.is_finite() && (phase == TouchPhase::Start || points != 0.0) {
                        self.last_trackpad = Some(now);
                    }
                } else if points != 0.0 {
                    self.last_trackpad = None;
                }
            }
        }
        self.queued |= wheel != 0.0;
        (wheel, rebase)
    }
}

#[cfg(test)]
mod root_drawer_wheel_tests {
    use super::*;
    use egui::{Event, Modifiers, MouseWheelSource as Source, MouseWheelUnit as Unit, TouchPhase as Phase};

    fn layout() -> DrawerWheelLayout {
        DrawerWheelLayout {
            clip: Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(350.0, 200.0)),
            height: 500.0,
            scale: 1.0,
            measured_rows: 7,
        }
    }

    fn stamp(frame: u64, layout: DrawerWheelLayout) -> (u64, egui::ViewportId, u64, DrawerWheelLayout) {
        (1, egui::ViewportId::ROOT, frame, layout)
    }

    fn wheel(source: Source, phase: Phase, y: f32) -> Event {
        Event::MouseWheel { unit: Unit::Point, delta: egui::vec2(0.0, y),
            phase, source, modifiers: Modifiers::NONE }
    }

    #[test]
    fn root_drawer_wheel_y_live_child_then_dpad_retires_queued_motion_at_both_refresh_rates() {
        for hz in [60.0, 120.0] {
            let mut owner = DrawerWheelAnchor::default();
            let l = layout();
            let opts = egui::InputOptions::default();
            let t = |n| 1.0 + f64::from(n) / hz;
            let d = [wheel(Source::Trackpad, Phase::Move, -14.0)];
            let m = [wheel(Source::Momentum, Phase::Move, -7.0)];
            assert_eq!(owner.wheel_y(stamp(1,l),t(1),false,true,&[],opts,500.0),(0.0,false));
            assert_eq!(owner.wheel_y(stamp(2,l),t(2),false,true,&d,opts,500.0),(-14.0,false));
            assert_eq!(owner.wheel_y(stamp(3,l),t(3),false,true,&m,opts,500.0),(-7.0,false));
            // A second pass never spends the same raw sample again.
            assert_eq!(owner.wheel_y(stamp(3,l),t(3),false,true,&m,opts,500.0),(0.0,false));
            // Direction/held stick at the old painted offset retires the wheel target.
            assert_eq!(owner.wheel_y(stamp(4,l),t(4),true,true,&m,opts,500.0),(0.0,true));
            assert_eq!(owner.wheel_y(stamp(5,l),t(5),false,true,&m,opts,500.0),(0.0,false));
            // A separate physical mouse wheel tick remains available.
            let fresh = [wheel(Source::Wheel, Phase::Move, 9.0)];
            assert_eq!(owner.wheel_y(stamp(6,l),t(6),false,true,&fresh,opts,500.0),(9.0,false));
        }
    }

    #[test]
    fn root_drawer_wheel_y_dpi_and_equal_total_title_reflow_break_previous_owner() {
        for change in [
            DrawerWheelLayout { scale: 1.5, ..layout() },
            DrawerWheelLayout { measured_rows: 8, ..layout() },
            DrawerWheelLayout { height: 538.0, ..layout() },
        ] {
            let mut owner = DrawerWheelAnchor::default();
            let opts = egui::InputOptions::default();
            let d = [wheel(Source::Trackpad, Phase::Move, -32.0)];
            let m = [wheel(Source::Momentum, Phase::Move, -17.0)];
            owner.wheel_y(stamp(1,layout()),1.0,false,true,&[],opts,500.0);
            assert_eq!(owner.wheel_y(stamp(2,layout()),1.01,false,true,&d,opts,500.0),(-32.0,false));
            assert_eq!(owner.wheel_y(stamp(3,change),1.02,false,true,&m,opts,500.0),(0.0,true));
            assert_eq!(owner.wheel_y(stamp(4,change),1.03,false,true,&[],opts,500.0),(0.0,false));
            assert_eq!(owner.wheel_y(stamp(5,change),1.04,false,true,&m,opts,500.0),(0.0,false));
            assert_eq!(owner.wheel_y(stamp(6,change),1.05,false,true,&d,opts,500.0),(-32.0,false));
        }
    }

    #[test]
    fn root_drawer_wheel_y_exit_reopen_or_gap_does_not_inherit_tail() {
        let mut owner = DrawerWheelAnchor::default();
        let l = layout();
        let opts = egui::InputOptions::default();
        let d = [wheel(Source::Trackpad, Phase::Move, -24.0)];
        let m = [wheel(Source::Momentum, Phase::Move, -12.0)];
        owner.wheel_y(stamp(10,l),1.0,false,true,&[],opts,500.0);
        assert_eq!(owner.wheel_y(stamp(11,l),1.01,false,true,&d,opts,500.0),(-24.0,false));
        assert_eq!(owner.wheel_y(stamp(12,l),1.02,true,true,&m,opts,500.0),(0.0,true));
        assert_eq!(owner.wheel_y(stamp(12,l),1.02,false,true,&m,opts,500.0),(0.0,false));
        assert_eq!(owner.wheel_y(stamp(13,l),1.03,false,true,&m,opts,500.0),(0.0,false));
        assert_eq!(owner.wheel_y(stamp(14,l),1.04,false,true,&d,opts,500.0),(-24.0,false));
        assert_eq!(owner.wheel_y(stamp(20,l),1.14,false,true,&m,opts,500.0),(0.0,true));
        assert_eq!(DrawerWheelAnchor::default().wheel_y(stamp(21,l),1.15,false,true,&m,opts,500.0),(0.0,false));
    }

    #[test]
    fn root_drawer_wheel_y_source_and_units_do_not_repurpose_zoom_or_old_momentum() {
        let mut owner = DrawerWheelAnchor::default();
        let l = layout();
        let opts = egui::InputOptions::default();
        owner.wheel_y(stamp(1,l),1.0,false,true,&[],opts,500.0);
        let with = |unit, y, modifiers| Event::MouseWheel {
            unit, delta: egui::vec2(0.0,y), phase: Phase::Move, source: Source::Wheel, modifiers,
        };
        let edges = [wheel(Source::Momentum, Phase::Move, 42.0), wheel(Source::Wheel, Phase::Move, f32::NAN),
            with(Unit::Line, 2.0, Modifiers::NONE), with(Unit::Page, -1.0, Modifiers::NONE),
            with(Unit::Page, 5.0, opts.zoom_modifier)];
        assert_eq!(owner.wheel_y(stamp(2,l),1.01,false,true,&edges,opts,500.0),
            (opts.line_scroll_speed * 2.0 - 500.0,false));
        assert_eq!(owner.wheel_y(stamp(3,l),1.02,false,false,&edges,opts,500.0),(0.0,false));
    }

    #[test]
    fn root_drawer_egui_frame_ignores_unowned_smooth_tail_after_direction() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let l = layout();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(430.0, 300.0));
        let mut scroll = Scroller { pos: 40.0, target: 40.0, ..Default::default() };
        let mut focus = Focus::default();
        for (idx, (source, direction, expected)) in [
            (None, None, 0.0),
            (Some(Source::Trackpad), None, -30.0),
            (Some(Source::Momentum), Some(Dir::Down), 0.0),
            (None, None, 0.0),
            (Some(Source::Wheel), None, -30.0),
        ].into_iter().enumerate() {
            let mut events = vec![Event::PointerMoved(l.clip.center())];
            if let Some(source) = source { events.push(wheel(source, Phase::Move, -30.0)); }
            focus.last_dir = direction;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, time: Some(1.0 + idx as f64 / 120.0), ..Default::default()
            }, |ui| {
                ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = -113.0);
                let wheel = scroll.root_drawer_wheel_y(
                    ui, &focus, l.clip, l.height, l.scale, l.measured_rows, true, false,
                );
                assert_eq!(wheel, expected);
                if idx == 2 { assert_eq!(scroll.target, scroll.pos); }
                scroll.target -= wheel;
            });
            textures.finish(&mut out);
        }
        assert_eq!(scroll.target, 70.0);
    }

    #[test]
    fn root_drawer_wheel_y_elapsed_gap_does_not_authorize_late_momentum() {
        let mut owner = DrawerWheelAnchor::default();
        let opts = egui::InputOptions::default();
        let l = layout();
        owner.wheel_y(stamp(1,l),1.0,false,true,&[],opts,500.0);
        let d = [wheel(Source::Trackpad, Phase::Move, -24.0)];
        let m = [wheel(Source::Momentum, Phase::Move, -12.0)];
        assert_eq!(owner.wheel_y(stamp(2,l),1.01,false,true,&d,opts,500.0),(-24.0,false));
        assert_eq!(owner.wheel_y(stamp(3,l),1.17,false,true,&m,opts,500.0),(0.0,false));
        assert_eq!(owner.wheel_y(stamp(4,l),f64::NAN,false,true,&m,opts,500.0),(0.0,true));
    }
}

/// A single stock-QAM contact owner crosses tabs, while scroll offsets belong
/// to each section. Never let an unpainted visit donate its release to another.
#[derive(Default)]
pub(super) struct QamStockPan {
    drag: DrawerPointerDrag,
    owner: Option<(Id, Rect)>,
    frame: Option<(u64, egui::ViewportId, u64)>,
    result: (bool, bool),
    height: f32,
}
impl QamStockPan {
    pub(super) fn owns_contact(&self) -> bool {
        self.drag.contact.is_some() || self.drag.drain_release || self.drag.cancelled_release
    }
    pub(super) fn measured(&mut self, height: f32) {
        self.height = if height.is_finite() { height.max(0.0) } else { 0.0 };
    }
    pub(super) fn frame(&mut self, ui: &Ui, focus: &mut Focus, scroll: &mut Scroller,
        clip: Rect, scope: Option<Id>) -> (bool, bool) {
        let ctx = ui.ctx();
        let frame = (input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr());
        let clip = clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
        let owner = scope.filter(|_| !focus.paused && !focus.restoring && !focus.drawer_owner_retired
            && focus.last_dir.is_none() && !ctx.will_discard() && ui.is_enabled() && ui.is_visible()
            && !ui.is_sizing_pass() && rect_is_finite(clip) && clip.is_positive()).map(|scope| (scope, clip));
        if self.frame == Some(frame) && self.owner == owner { return self.result; }
        let adjacent = self.frame.is_some_and(|old| old.0 == frame.0 && old.1 == frame.1
            && old.2.checked_add(1) == Some(frame.2));
        let changed = self.owner != owner || !adjacent;
        let was_held = self.owns_contact();
        let (down_inside, outside) = ui.input(|i| {
            let mut held = was_held;
            let mut down = false;
            let mut outside = false;
            for event in &i.raw.events {
                match event {
                    egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:true,..}
                        if clip.contains(*pos) => { down=true; held=true; }
                    egui::Event::PointerMoved(pos) | egui::Event::PointerButton {pos,..} if held =>
                        outside |= !clip.contains(*pos),
                    _=>{}
                }
            }
            (down,outside)
        });
        if changed || outside {
            self.drag = DrawerPointerDrag { cancelled_release: was_held || (owner.is_some() && down_inside), ..Default::default() };
            if self.owner != owner { self.height = 0.0; }
        }
        self.owner = owner;
        self.frame = Some(frame);
        // The initial paint establishes extent/owner. Do not start a contact
        // on newly revealed or covered geometry, or steal a child control.
        if (changed || owner.is_none()) && !self.owns_contact() {
            self.result = (false,false);
            return self.result;
        }
        let sample = ui.input(|i| self.drag.update(&i.raw.events, clip, owner.is_some() && !changed && !outside));
        let horizontal = sample.horizontal || self.drag.contact.is_some_and(|contact| contact.axis == Some(false));
        // Horizontal controls own their entire original gesture, including up;
        // vertical gestures own the row/blank and never activate a control.
        let blocked = sample.blocked && (!horizontal || changed || outside);
        let manual = owner.is_some() && (sample.hold_visible || sample.started || blocked);
        if manual {
            scroll.target = scroll.pos;
            scroll.drawer_anchor = focus.current.map(|id| (id, false));
            if !changed && !outside && sample.scroll.is_finite() && sample.scroll != 0.0 {
                scroll.target += sample.scroll;
                scroll.pos = scroll.target;
                scroll.clamp(self.height, clip.height());
                ctx.request_repaint();
            }
        }
        if blocked { focus.suppress_drawer_pointer(); }
        self.result = (manual,blocked);
        self.result
    }
}

/// Smooth scrolling toward a target that follows the focus.
#[derive(Default, Clone, Copy, Debug)]
pub struct Scroller {
    pub pos: f32,
    pub target: f32,
    drawer_anchor: Option<(Id, bool)>,
    drawer_drag: DrawerPointerDrag,
    drawer_gesture_frame: Option<(u64, egui::ViewportId, u64, Rect, bool)>,
    drawer_gesture_sample: DrawerDragSample,
    drawer_press: Option<DrawerPress>,
    drawer_wheel: DrawerWheelAnchor,
}

impl Scroller {
    /// Quarantine a contact crossing into a differently owned view.
    pub(super) fn cancel_drawer_gesture(&mut self) -> bool {
        let retired = self.drawer_drag.contact.take().is_some()
            || self.drawer_drag.drain_release || self.drawer_drag.cancelled_release;
        self.drawer_drag.drain_release = false;
        self.drawer_drag.cancelled_release = retired;
        self.drawer_press = None;
        if self.drawer_wheel.retire() { self.target = self.pos; }
        // Preserve the frame stamp: reopening in the same frame must not
        // re-read the raw down from the old owner.
        self.drawer_gesture_sample = DrawerDragSample { blocked: retired, cancelled_only: retired,
            ..Default::default() };
        retired
    }

    /// Only called by Steam Main Menu and Power lists before row hit tests.
    /// Return true for the latched drag, including release onto the scrim.
    pub(super) fn drawer_gesture(&mut self, ui: &Ui, focus: &mut Focus, bounds: Rect, active: bool) -> bool {
        let ctx = ui.ctx();
        let key = (input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr(), bounds, active);
        let repeated = self.drawer_gesture_frame.is_some_and(|old|
            (old.0, old.1, old.2) == (key.0, key.1, key.2));
        let owner_changed = self.drawer_gesture_frame.is_some_and(|old|
            (old.0, old.1) != (key.0, key.1));
        if owner_changed {
            self.cancel_drawer_gesture();
        }
        let owner_retired = focus.drawer_owner_retired || focus.restoring || focus.paused;
        let sample = if self.drawer_gesture_frame == Some(key) && !focus.drawer_owner_retired {
            self.drawer_gesture_sample
        } else {
            let directional_owner = active && focus.last_dir.is_some();
            let contact_admitted = active && !directional_owner && !owner_retired;
            let mut sample = if repeated || owner_changed {
                self.drawer_drag.update(&[], bounds, contact_admitted)
            } else {
                ui.input(|i| self.drawer_drag.update(&i.raw.events, bounds, contact_admitted))
            };
            if owner_retired && active && sample.blocked && !directional_owner {
                sample.cancelled_only = true;
                sample.hold_visible = true;
            }
            // A real controller direction may move focus; the competing
            // old contact must not also drag or donate its later release.
            sample.controller_won = directional_owner && sample.blocked;
            self.drawer_gesture_frame = Some(key);
            self.drawer_gesture_sample = sample;
            sample
        };
        if sample.blocked {
            self.drawer_press = None;
            if focus.drawer_owner_retired && focus.primary_contact_active {
                // Only the actual drawer consumer extends explicit owner
                // retirement through its still-held projected release.
                focus.cancelled_pointer_release = true;
            }
            let drained = focus.input_frame == Some((key.0, key.1, key.2))
                && isolated_primary_release(focus.primary_projection)
                && ui.input(|i| i.raw.focused && i.viewport().focused != Some(false)
                    && i.viewport().minimized != Some(true) && !i.pointer.any_down()
                    && !i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))));
            // Only an already-projected, isolated terminal up may newly register
            // passive geometry; it never restores a retired press or a Response.
            if sample.cancelled_only || sample.ended || (active && drained) {
                focus.register_retired_drawer_geometry();
            } else if !(drained && focus.pointer_registration_only) {
                // An inactive consumer must not erase the active owner's passive row.
                focus.suppress_drawer_pointer();
            }
        } else if sample.hold_visible {
            if !repeated && !owner_changed && active && sample.started {
                self.drawer_press = Some(sample.origin.map_or(DrawerPress::NoRow, |p| focus.drawer_press_at(p)));
            }
            focus.bind_drawer_press(self.drawer_press.unwrap_or(DrawerPress::NoRow));
        } else {
            self.drawer_press = None;
        }
        // The first contact always stops animation at the painted position
        // and disables automatic focus-follow, even when already settled.
        if !repeated && !owner_changed && active && sample.started && !sample.blocked && self.pos.is_finite() {
            self.target = self.pos;
            self.drawer_anchor = focus.current.map(|id| (id, false));
        }
        if !repeated && !owner_changed && active && sample.scroll.is_finite() && sample.scroll != 0.0 {
            self.target = self.pos + sample.scroll;
            self.pos = self.target;
            self.drawer_anchor = focus.current.map(|id| (id, false));
            ui.ctx().request_repaint();
        }
        sample.blocked
    }

    /// Consume attributable current input, never the viewport's smooth tail.
    /// This scope is installed only by the native Main Menu host.
    pub(super) fn root_drawer_wheel_y(
        &mut self, ui: &Ui, focus: &Focus, clip: Rect, height: f32, scale: f32, measured_rows: u64,
        active: bool, stick_scrolling: bool,
    ) -> f32 {
        let ctx = ui.ctx();
        let clip = clip.intersect(ui.clip_rect());
        let frame = (input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr());
        let gesture_here = self.drawer_gesture_frame.is_some_and(|old| (old.0, old.1, old.2) == frame);
        let blocked = !active || !ui.is_enabled() || !ui.is_visible() || ctx.will_discard()
            || focus.drawer_owner_retired || focus.restoring || focus.paused
            || focus.last_dir.is_some() || stick_scrolling
            || (gesture_here && (self.drawer_gesture_sample.blocked || self.drawer_gesture_sample.hold_visible))
            || !rect_is_finite(clip) || !clip.is_positive() || !height.is_finite();
        if self.target == self.pos { self.drawer_wheel.queued = false; }
        let layout = DrawerWheelLayout { clip, height, scale, measured_rows };
        let options = ctx.options(|o| o.input_options);
        let pointed = ui.rect_contains_pointer(clip);
        let (wheel, rebase) = ui.input(|i| self.drawer_wheel.wheel_y(
            (frame.0, frame.1, frame.2, layout), i.time,
            blocked || !i.raw.focused || i.viewport().focused == Some(false)
                || i.viewport().minimized == Some(true)
                || i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))),
            pointed, &i.events, options, i.viewport_rect().height(),
        ));
        if rebase { self.target = self.pos; }
        wheel
    }

    /// Preserve a controller's exact return target, but not a wheel's old
    /// interpolation after opening and returning from an owned child.
    pub(super) fn root_drawer_bookmark_target(&self) -> f32 {
        if self.drawer_wheel.queued { self.pos } else { self.target }
    }

    /// Labels and asynchronous status rows can move the selected button
    /// after a controller press. Follow it until the user scrolls manually.
    /// Remember that choice even after the wheel or stick returns to rest.
    pub fn follow_drawer(&mut self, focus: &Focus, viewport: Rect, manual: bool) {
        let (Some(id), Some((rect, Place::Page))) = (focus.current, focus.focused()) else {
            self.drawer_anchor = None;
            return;
        };
        let current_gesture = self.drawer_gesture_frame.is_some_and(|stamp|
            focus.input_frame == Some((stamp.0,stamp.1,stamp.2)));
        let controller_reveal = current_gesture && self.drawer_gesture_sample.controller_won && focus.moved;
        if controller_reveal { self.target = self.pos; }
        let tracking = (!manual || controller_reveal) && !focus.by_pointer
            && !(current_gesture && self.drawer_gesture_sample.hold_visible)
            && (focus.moved || self.drawer_anchor.is_none_or(|(previous, enabled)| previous != id || enabled));
        self.drawer_anchor = Some((id, tracking));
        if tracking && viewport.height() > 0.0 {
            let top = rect.top() - viewport.top() + self.pos;
            self.reveal(top, top + rect.height().min(viewport.height()), viewport.height(), 10.0);
        }
    }

    /// Bring `start..end` (content coordinates) into a view of `view` length,
    /// keeping `margin` of room around it. Tall items (`end - start > view`)
    /// align their top to the viewport so they are never clipped behind a header.
    pub fn reveal(&mut self, start: f32, end: f32, view: f32, margin: f32) {
        if !start.is_finite() || !end.is_finite() || !view.is_finite() || view <= 0.0 {
            return;
        }
        let (start, end) = if start <= end { (start, end) } else { (end, start) };
        let visible_end = end.min(start + view);
        let max_margin = ((view - (visible_end - start)) * 0.5).max(0.0);
        let margin = if margin.is_finite() { margin.max(0.0) } else { 0.0 }.min(max_margin);
        if !self.target.is_finite() {
            self.target = 0.0;
        }
        if start - margin < self.target {
            self.target = (start - margin).max(0.0);
        } else if visible_end + margin > self.target + view {
            self.target = (visible_end + margin - view).max(0.0);
        }
    }

    pub fn clamp(&mut self, content: f32, view: f32) {
        let max_scroll = if content.is_finite() && view.is_finite() {
            (content - view.max(0.0)).max(0.0)
        } else {
            0.0
        };
        if !self.target.is_finite() {
            self.target = 0.0;
        }
        self.target = self.target.clamp(0.0, max_scroll);
        if !self.pos.is_finite() {
            self.pos = self.target;
        } else {
            self.pos = self.pos.clamp(0.0, max_scroll);
        }
    }

    /// Move toward the target; true while still moving.
    pub fn step(&mut self, ui: &Ui) -> bool {
        self.step_with(ui, None, || ui.ctx().request_repaint())
    }

    /// The admitted ROOT body already painted at its previous offset.
    pub(super) fn step_root(&mut self, ui: &Ui, painted_pos: f32) -> bool {
        self.step_root_at(ui, painted_pos, std::time::Instant::now)
    }

    fn step_root_at(
        &mut self, ui: &Ui, painted_pos: f32, now: impl FnOnce() -> std::time::Instant,
    ) -> bool {
        if !super::frame_pacer::owns_root_scroll(ui.ctx()) {
            return self.step(ui);
        }
        self.step_with(ui, Some(painted_pos), || {
            super::frame_pacer::request_root_scroll_repaint_at(ui.ctx(), now());
        })
    }

    fn step_with(&mut self, ui: &Ui, painted_pos: Option<f32>, repaint: impl FnOnce()) -> bool {
        if !self.target.is_finite() {
            self.target = 0.0;
        }
        if !self.pos.is_finite() {
            self.pos = self.target;
        }
        // The actual draw calls wheel/focus-follow AFTER drawer_gesture and
        // before this step. A still-owned contact or its release is a
        // same-frame freeze, not just an early assignment to target. A
        // distinct later controller/scroll frame remains free to advance.
        if self.drawer_gesture_sample.hold_visible && self.drawer_gesture_frame.is_some_and(|stamp|
            (stamp.0,stamp.1,stamp.2) == (input_context_id(ui.ctx()),ui.ctx().viewport_id(),ui.ctx().cumulative_frame_nr()))
        {
            self.target = self.pos;
            return false;
        }
        if super::paint::is_reduced_motion_ctx(ui.ctx()) {
            self.pos = self.target;
            // Snap without animation, but correct the already-painted ROOT
            // body if clamp or reveal changed its offset after drawing.
            if painted_pos.is_some_and(|painted| painted != self.pos) {
                repaint();
            }
            return false;
        }
        let raw_dt = ui.input(|i| i.stable_dt);
        let dt = if raw_dt.is_finite() { raw_dt.clamp(0.0, 0.1) } else { 0.0 };
        let k = 1.0 - (-dt * 12.0).exp();
        self.pos += (self.target - self.pos) * k;
        let settled = (self.target - self.pos).abs() < 0.5;
        if settled {
            self.pos = self.target;
        }
        if !settled || painted_pos.is_some_and(|painted| painted != self.pos) {
            repaint();
        }
        !settled
    }
}

/// Ease-out cubic.
pub fn ease(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// 0→1 over `secs` since `start`, eased (and keeps painting until done).
/// Under reduced-motion mode, snaps immediately to `1.0` with zero idle repaint tail.
pub fn since(ui: &Ui, start: f64, secs: f32) -> f32 {
    if super::paint::is_reduced_motion_ctx(ui.ctx()) || !secs.is_finite() || secs <= 0.0 {
        return 1.0;
    }
    let e = ((ui.input(|i| i.time) - start) as f32 / secs).clamp(0.0, 1.0);
    if e < 1.0 {
        ui.ctx().request_repaint();
    }
    ease(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn retirement_row_horizontal_edges_do_not_select_global_chrome() {
        let cancel = Id::unique(("bp-manage-uninst-cancel", 553420u32));
        let confirm = cancel.with("retain");
        let items = [(super::super::top_bell_id(), 1497., 8., 57., 56., Place::Bar), (super::super::top_avatar_id(), 1842., 8., 64., 56., Place::Bar),
            (super::super::top_logo_id(), 12., 8., 54., 56., Place::Bar), (cancel, 85., 315., 1750., 95., Place::Page), (confirm, 85., 421., 1750., 95., Place::Page)];
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus { current: Some(cancel), ..Default::default() };
        for (dir, target) in [(None,cancel),(Some(Dir::Right),cancel),(Some(Dir::Left),cancel),(Some(Dir::Down),confirm),
            (Some(Dir::Right),confirm),(Some(Dir::Left),confirm),(Some(Dir::Up),cancel),(Some(Dir::Up),super::super::top_bell_id()),(Some(Dir::Right),super::super::top_avatar_id())] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.,1080.))), ..Default::default() }, |ui| {
                focus.begin(ui, dir, false);
                for (id,x,y,w,h,place) in items {
                    let hit = focus.item(ui, id, Rect::from_min_size(egui::pos2(x,y), egui::vec2(w,h)), ui.clip_rect(), place);
                    assert_eq!(hit.focused, id == target, "{dir:?}"); assert!(!hit.activated);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn drawer_keeps_a_button_visible_when_status_arrives() {
        let mut scroll = Scroller::default();
        let id = Id::unique("color");
        let view = Rect::from_min_size(egui::pos2(0., 100.), egui::vec2(300., 200.));
        let mut focus = Focus { current: Some(id), ..Default::default() };
        focus.items.push(Item {id, rect: Rect::from_min_size(egui::pos2(0., 230.), egui::vec2(200., 50.)), place: Place::Page, pointer_rect: None});
        scroll.follow_drawer(&focus, view, false);
        assert_eq!(scroll.target, 0.);
        focus.items[0].rect = focus.items[0].rect.translate(egui::vec2(0., 160.));
        scroll.follow_drawer(&focus, view, false);
        assert_eq!(scroll.target, 150.);
        // Manual wheel or stick input deliberately scrolls past this item.
        scroll.target = 12.;
        scroll.follow_drawer(&focus, view, true);
        scroll.follow_drawer(&focus, view, false);
        assert_eq!(scroll.target, 12.);
        focus.moved = true;
        scroll.follow_drawer(&focus, view, false);
        assert_eq!(scroll.target, 150.);
        focus.by_pointer = true;
        scroll.target = 3.;
        scroll.follow_drawer(&focus, view, false);
        assert_eq!(scroll.target, 3.);
    }

    #[test]
    fn wave3_drawer_restore_preserves_id_without_stale_ring_motion_in_both_skins() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        for skin in ActiveSkin::ALL {
            for scale in [1.0, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
                let a = Id::unique("wave3-a");
                let b = Id::unique("wave3-b");
                let mut focus = Focus { current: Some(a), ..Default::default() };
                let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 340.0));
                let card = |y| Rect::from_min_size(egui::pos2(20.0, y), egui::vec2(120.0, 32.0)*scale);
                let mut frame = |focus: &mut Focus, tick, dir| {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), time: Some(tick), ..Default::default()
                    }, |ui| {
                        focus.begin(ui, dir, false);
                        focus.item(ui, a, card(20.0), view, Place::Page);
                        focus.item(ui, b, card(170.0), view, Place::Page);
                        focus.end(&[a], b);
                        focus.paint_ring(ui, &Theme::default(), scale, 4.0, view);
                    });
                    textures.finish(&mut out);
                    out
                };
                let _ = frame(&mut focus, 1.0, None);
                let _ = frame(&mut focus, 1.02, Some(Dir::Down));
                assert_eq!(focus.current, Some(b));
                focus.pause_frame();
                assert_eq!(focus.current, Some(b));
                assert!(!focus.steam_ring_anim.is_animating());
                assert!(!focus.ring_spring.is_animating());
                assert!(focus.ring_spring.rect().is_none());
                super::super::paint::set_reduced_motion_ctx(&ctx, true);
                let _ = frame(&mut focus, 2.0, None);
                let _ = frame(&mut focus, 2.1, None);
                let out = frame(&mut focus, 2.2, None);
                assert_eq!(focus.current, Some(b));
                assert_eq!(focus.ring_spring.rect(), Some(card(170.0)));
                assert!(!focus.steam_ring_anim.is_animating());
                assert!(out.viewport_output.values().all(|v| v.repaint_delay > std::time::Duration::ZERO));
            }
        }
    }

    // A fresh, unpublished viewport is SteamGameMode; legacy expectations
    // must explicitly select AuroraDefault rather than changing global defaults.
    use super::super::steam_skin_switch::{ActiveSkin, publish_active_skin};

    const RING_FIXTURE_SKINS: [Option<ActiveSkin>; 3] = [
        Some(ActiveSkin::AuroraDefault),
        Some(ActiveSkin::SteamGameMode),
        None,
    ];

    fn ring_fixture_context(skin: Option<ActiveSkin>) -> egui::Context {
        let ctx = egui::Context::default();
        if let Some(skin) = skin {
            publish_active_skin(&ctx, skin);
        }
        assert_eq!(
            super::super::paint::is_steam_skin_ctx(&ctx),
            skin != Some(ActiveSkin::AuroraDefault),
        );
        super::super::paint::set_reduced_motion_ctx(&ctx, false);
        ctx
    }

    // Inspect actual egui output: a Steam animated white outline, not the six
    // Aurora glow strokes. The initial flash must be on the drawn target,
    // and neither the outline nor flash may escape its assigned clip.
    fn assert_steam_focus_outline(
        output: &egui::FullOutput,
        focus: &Focus,
        bounds: Rect,
        clip: Rect,
    ) {
        let outlines: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some((shape.clip_rect, rect)),
            _ => None,
        }).collect();
        assert_eq!(outlines.len(), 1);
        let (ring_clip, outline) = outlines[0];
        assert_eq!(ring_clip, clip);
        assert_eq!(outline.rect.center(), bounds.center());
        assert_eq!(outline.rect, bounds.expand(2.0));
        let sample = focus.steam_ring_anim.sample();
        assert!(sample.animating);
        assert!(outline.stroke.width > 2.0 && outline.stroke.width <= 12.0);
        assert_eq!(outline.stroke.width, sample.outline_width_px);
        assert!(sample.outline_alpha > 0.0);
        assert_eq!(outline.stroke.color, Color32::WHITE.gamma_multiply(sample.outline_alpha));
        assert!(sample.flash_alpha > 0.0);
        assert!(output.shapes.iter().any(|shape| {
            shape.clip_rect == clip && matches!(&shape.shape,
                egui::Shape::Rect(rect) if rect.rect == bounds
                    && rect.fill == Color32::WHITE.gamma_multiply(sample.flash_alpha))
        }), "Steam ring flash must paint the actual target and share its clip");
    }

    #[test]
    fn page_ring_tracks_the_drawn_bounds_and_respects_the_footer() {
        for skin in RING_FIXTURE_SKINS {
            page_ring_tracks_the_drawn_bounds_and_respects_the_footer_for_skin(skin);
        }
    }

    fn page_ring_tracks_the_drawn_bounds_and_respects_the_footer_for_skin(skin: Option<ActiveSkin>) {
        let ctx = ring_fixture_context(skin);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 240.0));
        let content = Rect::from_min_max(screen.min, egui::pos2(300.0, 180.0));
        let id = Id::unique("scrolling-card");
        let mut focus = Focus { current: Some(id), ..Default::default() };
        for y in [134.0, 112.0] {
            let bounds = Rect::from_min_size(egui::pos2(50.0, y), egui::vec2(110.0, 85.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                focus.item(ui, id, bounds, content, Place::Page);
                focus.ring_around(bounds, 12.0);
                focus.paint_ring(ui, &Theme::default(), 1.0, 12.0, content);
            });
            textures.finish(&mut output);
            let rectangles: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some((shape.clip_rect, rect.rect)),
                _ => None,
            }).collect();
            if skin == Some(ActiveSkin::AuroraDefault) {
                assert_eq!(rectangles.len(), 6);
                for (clip, rect) in &rectangles {
                    assert_eq!(*clip, content);
                    assert_eq!(rect.center(), bounds.center());
                }
                assert_eq!(rectangles.last().unwrap().1, bounds.expand(2.0));
            } else {
                assert_steam_focus_outline(&output, &focus, bounds, content);
            }
        }
    }

    #[test]
    fn ring_around_clipped_respects_custom_container_clip() {
        for skin in RING_FIXTURE_SKINS {
            ring_around_clipped_respects_custom_container_clip_for_skin(skin);
        }
    }

    fn ring_around_clipped_respects_custom_container_clip_for_skin(skin: Option<ActiveSkin>) {
        let ctx = ring_fixture_context(skin);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let drawer = Rect::from_min_max(egui::pos2(200.0, 20.0), egui::pos2(390.0, 220.0));
        let id = Id::unique("drawer-row");
        let mut focus = Focus { current: Some(id), ..Default::default() };
        let bounds = Rect::from_min_size(egui::pos2(210.0, 40.0), egui::vec2(160.0, 50.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, id, bounds, drawer, Place::Bar);
            focus.ring_around_clipped(bounds, 10.0, drawer);
            focus.paint_ring(ui, &Theme::default(), 1.0, 10.0, screen);
        });
        textures.finish(&mut output);
        let clips: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(shape.clip_rect),
            _ => None,
        }).collect();
        if skin == Some(ActiveSkin::AuroraDefault) {
            assert_eq!(clips.len(), 6);
            assert!(clips.iter().all(|c| *c == drawer));
        } else {
            assert_steam_focus_outline(&output, &focus, bounds, drawer);
        }
    }

    #[test]
    fn m29zi_root_scroller_respects_current_frame_cap_without_retiring_focus() {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        use super::super::frame_pacer::{cap_fps_wait, enter_frame_cap_wait_at};

        for (locale, scale) in [("zh-CN", 1.0), ("en", 1.42), ("zh-CN", 1.5)] {
            let ctx = egui::Context::default();
            let other = egui::Context::default();
            let root = egui::ViewportId::ROOT;
            let child = egui::ViewportId::from_hash_of("w53-native-layer");
            let mut textures = FrameTextures::default();
            let observed = Arc::new(Mutex::new(Vec::new()));
            let observer = observed.clone();
            ctx.set_repaint_observer(move |info| {
                observer.lock().unwrap().push((info.viewport_id, info.delay));
            });
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 180.0));
            let offscreen = Rect::from_min_size(egui::pos2(10.0, 160.0), egui::vec2(140.0, 30.0));
            let opener = Id::new("w53-scroll-opener");
            let mut focus = Focus { current: Some(opener), ..Default::default() };
            let mut scroll = Scroller::default();
            let mut tick = 0;
            let next_slot = Duration::from_nanos(1);
            let remaining = cap_fps_wait(true, None).unwrap() - Duration::from_millis(3);
            let mut pass = |mode: &str, expected: Option<Duration>| {
                tick += 1;
                let viewport = if mode == "child" { child } else { root };
                let start = Instant::now();
                let wait = cap_fps_wait(mode != "uncapped", None);
                let _outer = (mode == "child").then(|| enter_frame_cap_wait_at(Some(&ctx), wait, start));
                let mut raw = egui::RawInput {
                    viewport_id: viewport,
                    screen_rect: Some(screen),
                    time: Some(1.0 + f64::from(tick) / 60.0),
                    ..Default::default()
                };
                raw.viewports.entry(viewport).or_default().native_pixels_per_point = Some(scale);
                let mut frame = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let _cap = (mode != "child").then(|| {
                        let owner = if mode == "foreign" { &other } else { ui.ctx() };
                        enter_frame_cap_wait_at(Some(owner), wait, start)
                    });
                    super::super::paint::set_reduced_motion_ctx(ui.ctx(), mode == "reduced");
                    let press = mode == "input";
                    focus.begin(ui, None, press);
                    if press {
                        scroll.reveal(offscreen.top(), offscreen.bottom(), 100.0, 10.0);
                        // An independently admitted input wake is never delayed by the scroller.
                        ui.ctx().request_repaint();
                    } else if mode == "snap" {
                        scroll.target = scroll.pos + 0.2;
                    } else if !matches!(mode, "warm" | "idle") {
                        scroll.target = scroll.pos + 100.0;
                    }
                    let painted = scroll.pos;
                    let row = offscreen.translate(egui::vec2(0.0, -painted));
                    let clip = Rect::from_min_max(screen.min, egui::pos2(screen.right(), 100.0));
                    let activated = focus.item(ui, opener, row, clip, Place::Page).activated;
                    ui.painter().text(row.left_top(), egui::Align2::LEFT_TOP,
                        if locale == "zh-CN" { "浏览项目" } else { "Browse items" },
                        egui::FontId::proportional(14.0), egui::Color32::WHITE);
                    if mode == "hold" {
                        scroll.drawer_gesture_frame = Some((input_context_id(ui.ctx()),
                            viewport, ui.ctx().cumulative_frame_nr(), screen, true));
                        scroll.drawer_gesture_sample.hold_visible = true;
                    }
                    let spend = if mode == "late" { 20 } else { 3 };
                    observed.lock().unwrap().clear();
                    let moving = scroll.step_root_at(ui, painted, || start + Duration::from_millis(spend));
                    let actual = observed.lock().unwrap().clone();
                    frame = Some((ui.ctx().viewport_id(), activated, press, moving, painted, actual));
                });
                textures.finish(&mut out);
                let (actual_viewport, activated, press, moving, painted, actual) = frame.unwrap();
                assert_eq!(actual_viewport, viewport);
                assert_eq!(activated, press);
                assert_eq!(actual, expected.map(|d| (viewport, d)).into_iter().collect::<Vec<_>>(), "{mode}");
                assert_eq!(focus.current, Some(opener));
                if mode == "snap" {
                    assert!(!moving && painted < scroll.pos && scroll.pos == scroll.target);
                } else if mode == "idle" || mode == "hold" {
                    assert!(!moving && painted == scroll.pos && scroll.pos == scroll.target);
                } else if mode == "reduced" {
                    assert!(!moving && painted < scroll.pos && scroll.pos == scroll.target);
                } else if mode != "warm" {
                    assert!(moving && scroll.pos < scroll.target);
                }
                if mode == "input" {
                    assert_eq!(out.viewport_output[&root].repaint_delay, Duration::ZERO);
                } else if mode == "capped" {
                    assert_eq!(out.viewport_output[&root].repaint_delay, remaining);
                }
            };

            for _ in 0..3 { pass("warm", None); }
            pass("capped", Some(remaining));
            pass("input", Some(remaining));
            pass("uncapped", Some(next_slot));
            pass("late", Some(next_slot));
            pass("foreign", Some(Duration::ZERO));
            pass("child", Some(Duration::ZERO));
            pass("snap", Some(remaining));
            pass("idle", None);
            pass("hold", None);
            pass("reduced", Some(remaining));
        }
    }

    #[test]
    fn w53_reduced_root_scroller_repaints_shortened_body_once() {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        use super::super::frame_pacer::{cap_fps_wait, enter_frame_cap_wait_at};

        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 180.0));
        let body = Rect::from_min_size(egui::pos2(0.0, 20.0), egui::vec2(320.0, 100.0));
        let earliest = Duration::from_millis(3);
        let wait = cap_fps_wait(true, None).unwrap();
        let cap_delay = wait - earliest;
        let marker = egui::Color32::from_rgb(53, 155, 69);
        let root = egui::ViewportId::ROOT;
        let footer = Id::new("w53-reduced-info-footer");

        for language in ["en", "zh-CN"] {
            for scale in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                let foreign = egui::Context::default();
                let mut textures = FrameTextures::default();
                let requests = Arc::new(Mutex::new(Vec::new()));
                let observer = requests.clone();
                ctx.set_repaint_observer(move |info| {
                    observer.lock().unwrap().push((info.viewport_id, info.delay));
                });

                let mut scroll = Scroller { pos: 240.0, target: 240.0, ..Default::default() };
                let mut focus = Focus { current: Some(footer), ..Default::default() };
                for (index, (height, owner, admitted, visible, offset, wake)) in [
                    (340.0, true, true, true, 240.0, None),
                    (200.0, true, true, false, 100.0, Some(cap_delay)),
                    (200.0, true, true, true, 100.0, None),
                    (200.0, true, true, true, 100.0, None),
                    // A covered body has no admitted step; do not schedule work.
                    (160.0, true, false, true, 100.0, None),
                    // A different ROOT context cannot schedule a late correction.
                    (100.0, false, true, false, 0.0, None),
                    (100.0, true, true, true, 0.0, None),
                ].into_iter().enumerate() {
                    let started = Instant::now();
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(1.0 + index as f64 / 60.0),
                        ..Default::default()
                    };
                    raw.viewports.entry(root).or_default().native_pixels_per_point = Some(scale);
                    let mut moving = false;
                    let mut activated = false;
                    let mut actual = Vec::new();
                    let mut out = ctx.run_ui(raw, |ui| {
                        let _frame = enter_frame_cap_wait_at(Some(if owner { ui.ctx() } else { &foreign }), Some(wait), started);
                        super::super::paint::set_reduced_motion_ctx(ui.ctx(), true);
                        let painted_pos = scroll.pos;
                        let end_row = Rect::from_min_size(
                            egui::pos2(body.left() + 8.0, body.top() + height - 18.0 - painted_pos),
                            egui::vec2(250.0, 16.0),
                        );
                        let painter = ui.painter().with_clip_rect(body);
                        painter.rect_filled(end_row, 0.0, marker);
                        painter.text(end_row.left_top(), egui::Align2::LEFT_TOP,
                            if language == "zh-CN" { "\u{6e38}\u{620f}\u{8d44}\u{6599}" } else { "Game description" },
                            egui::FontId::proportional(14.0), egui::Color32::WHITE);
                        focus.begin(ui, None, false);
                        activated = focus.item(ui, footer, end_row, body, Place::Page).activated;
                        // The production ROOT paints, then clamps to the current extent.
                        requests.lock().unwrap().clear();
                        if admitted {
                            scroll.clamp(height, body.height());
                            moving = scroll.step_root_at(ui, painted_pos, || started + earliest);
                        }
                        actual = requests.lock().unwrap().clone();
                    });
                    textures.finish(&mut out);

                    let frame_has_end_row = out.shapes.iter().any(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == marker =>
                            shape.clip_rect.contains_rect(rect.rect),
                        _ => false,
                    });
                    let where_ = (language, scale, index);
                    assert_eq!(actual, wake.map(|delay| (root, delay)).into_iter().collect::<Vec<_>>(), "{where_:?}");
                    assert_eq!(scroll.pos, offset, "{where_:?}");
                    assert_eq!(frame_has_end_row, visible, "{where_:?}");
                    assert_eq!(focus.current, Some(footer), "{where_:?}");
                    assert!(!moving && !activated, "{where_:?}");
                }
            }
        }
    }

    #[test]
    fn focused_a_press_succeeds_while_offscreen_mid_scroll() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 200.0));
        let clip = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 100.0));
        let id = Id::unique("offscreen-item");
        let mut focus = Focus { current: Some(id), ..Default::default() };
        let offscreen = Rect::from_min_size(egui::pos2(10.0, 150.0), egui::vec2(100.0, 40.0));
        let mut activated = false;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            activated = focus.item(ui, id, offscreen, clip, Place::Page).activated;
        });
        textures.finish(&mut output);
        assert!(activated, "Q-P1-4: focused A press must succeed while scrolling into view");
        assert!(focus.moved, "Q-P1-4: offscreen activation must mark moved to scroll into view");
    }

    #[test]
    fn w45_surface_return_waits_for_visible_opener_before_admitting_a() {
        let previous = egui::Context::default();
        let mut previous_textures = FrameTextures::default();
        let next = egui::Context::default();
        let mut next_textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let clip = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 100.0));
        let visible = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(100.0, 40.0));
        let hidden = visible.translate(egui::vec2(0.0, 120.0));
        let opener = Id::new("w45-surface-return-opener");
        let mut focus = Focus { current: Some(opener), ..Default::default() };

        for (use_previous, rect, press, accepted) in [
            (true, visible, false, false),
            (false, hidden, true, false),
            (false, hidden, true, false),
            (false, visible, true, false),
            (false, visible, true, true),
        ] {
            let (ctx, textures) = if use_previous {
                (&previous, &mut previous_textures)
            } else {
                (&next, &mut next_textures)
            };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                assert_eq!(focus.item(ui, opener, rect, clip, Place::Page).activated, accepted);
                focus.end(&[opener], opener);
                assert_eq!(focus.current, Some(opener));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w47_returned_opener_rejects_held_direction_until_visible_and_neutral() {
        use egui::{Event, Key, Modifiers, pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let clip = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 104.0));
        let opener = Id::new("w47-return-opener");
        let next = Id::new("w47-return-neighbor");
        let first = Rect::from_min_size(pos2(20.0, 16.0), vec2(150.0, 40.0));
        let second = Rect::from_min_size(pos2(20.0, 68.0), vec2(150.0, 30.0));
        let keyboard_edge = |pressed, repeat| Event::Key {
            key: Key::ArrowDown, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        let mut focus = Focus { current: Some(opener), ..Default::default() };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, opener, first, clip, Place::Page);
            focus.item(ui, next, second, clip, Place::Page);
        });
        textures.finish(&mut out);
        focus.pause_frame();
        for (events, hidden, expected) in [
            (vec![keyboard_edge(true, false)], true, opener),
            (vec![keyboard_edge(true, true)], true, opener),
            (vec![keyboard_edge(true, true)], false, opener),
            (vec![], false, opener), // no repeat edge: the physical key is still down
            (vec![keyboard_edge(true, true)], false, opener),
            (vec![keyboard_edge(false, false)], false, opener),
            (vec![keyboard_edge(true, false)], false, next),
        ] {
            let offset = if hidden { vec2(0.0, 120.0) } else { vec2(0.0, 0.0) };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let dir = crate::bigpicture::input::keyboard(ui.ctx(), false).into_iter().find_map(|p|
                    if let crate::bigpicture::Press::Move(dir) = p { Some(dir) } else { None });
                focus.begin(ui, dir, false);
                assert!(!focus.item(ui, opener, first.translate(offset), clip, Place::Page).activated);
                assert!(!focus.item(ui, next, second.translate(offset), clip, Place::Page).activated);
                focus.end(&[opener], next);
                assert_eq!(focus.current, Some(expected));
                if hidden { assert!(focus.moved, "hidden opener still asks the host to reveal it"); }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m49c_repaint_on_back_does_not_donate_return_repeat_or_a() {
        use egui::{pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let opener = Id::new("m49c-return-opener");
        let neighbor = Id::new("m49c-return-next");
        let first = Rect::from_min_size(pos2(20.0, 16.0), vec2(150.0, 40.0));
        let second = Rect::from_min_size(pos2(20.0, 88.0), vec2(150.0, 40.0));
        let mut focus = Focus { current: Some(opener), ..Default::default() };
        let raw = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(raw(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, opener, first, screen, Place::Page);
            focus.item(ui, neighbor, second, screen, Place::Page);
            focus.end(&[opener], neighbor);
        });
        textures.finish(&mut out);
        focus.pause_frame();
        let mut out = ctx.run_ui(raw(), |ui| {
            // The first active pass has the residue of B and held D-pad.
            // The retained repaint sees no mapped edge but is the same frame.
            for (dir, press) in [(Some(Dir::Down), true), (None, false)] {
                focus.begin(ui, dir, press);
                assert!(!focus.item(ui, opener, first, screen, Place::Page).activated);
                assert!(!focus.item(ui, neighbor, second, screen, Place::Page).activated);
                assert!(!focus.take_press());
                focus.end(&[opener], neighbor);
                assert_eq!(focus.current, Some(opener));
            }
        });
        textures.finish(&mut out);
        for (dir, press, expected, action) in [
            (Some(Dir::Down), false, opener, None), // still the pre-Back repeat
            (None, false, opener, None), // genuine different neutral frame
            (Some(Dir::Down), false, neighbor, None),
            (None, true, neighbor, Some(neighbor)),
        ] {
            let mut out = ctx.run_ui(raw(), |ui| {
                focus.begin(ui, dir, press);
                let mut actions = Vec::new();
                for (id, rect) in [(opener, first), (neighbor, second)] {
                    if focus.item(ui, id, rect, screen, Place::Page).activated { actions.push(id); }
                }
                focus.end(&[opener], neighbor);
                assert_eq!(focus.current, Some(expected));
                assert_eq!(actions, action.into_iter().collect::<Vec<_>>());
                assert!(!focus.take_press());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m55x_drawer_back_reconciles_shifted_rows_before_admitting_independent_repeat() {
        use crate::bigpicture::{input, Press};
        use egui::{Event, Key, Modifiers, pos2, vec2};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 340.0));
        let ids = ["first", "near", "opener", "tail", "footer", "child"].map(Id::new);
        let row = |y| Rect::from_min_size(pos2(20.0, y), vec2(200.0, 30.0));
        let key = |key, pressed, repeat| Event::Key {
            key, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        let mut parent = Focus { current: Some(ids[2]), ..Default::default() };
        let mut child = Focus::default();
        let original = [(ids[0], row(20.0), Place::Page), (ids[1], row(100.0), Place::Page),
            (ids[2], row(150.0), Place::Page), (ids[3], row(240.0), Place::Page),
            (ids[4], row(320.0), Place::Bar)];
        // Async refresh removes the opener and packs the list. A surviving
        // page row is closer to the saved opener than the scene default.
        let refreshed = [(ids[0], row(20.0), Place::Page), (ids[1], row(130.0), Place::Page),
            (ids[3], row(220.0), Place::Page), (ids[4], row(320.0), Place::Bar)];
        let mut time = 0.0;
        let mut paint = |focus: &mut Focus, rows: &[(Id, Rect, Place)], events: Vec<Event>,
                         expected_back, repaint| {
            time += 0.1;
            let mut active = Vec::new();
            let mut passes = 0;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, time: Some(time), ..Default::default()
            }, |ui| {
                let presses = input::keyboard(ui.ctx(), false);
                assert_eq!(presses.contains(&Press::B), expected_back && passes == 0);
                let dir = presses.iter().find_map(|p| if let Press::Move(d) = p { Some(*d) } else { None });
                focus.begin_drawer(ui, dir, presses.contains(&Press::A), |id| id == ids[4], true);
                for &(id, rect, place) in rows {
                    if focus.item(ui, id, rect, screen, place).activated { active.push(id); }
                }
                focus.end(&[ids[0]], ids[4]);
                assert!(!focus.take_press());
                if repaint && passes == 0 { ui.ctx().request_discard("m55x-return-reflow"); }
                passes += 1;
            });
            textures.finish(&mut out);
            if repaint { assert!(passes >= 2); }
            active
        };
        assert!(paint(&mut parent, &original, vec![], false, false).is_empty());
        assert_eq!(paint(&mut parent, &original, vec![key(Key::Enter, true, false)], false, false), [ids[2]]);
        parent.pause_frame();
        // A real mapped direction is held in the child's owner. B is mapped
        // from Escape; a simultaneous repeat is not an extra parent move.
        let child_rows = [(ids[5], row(50.0), Place::Page)];
        assert!(paint(&mut child, &child_rows, vec![
            key(Key::Enter, false, false), key(Key::ArrowDown, true, false),
            key(Key::S, true, false)], false, false).is_empty());
        assert!(paint(&mut child, &child_rows, vec![
            key(Key::Escape, true, false), key(Key::ArrowDown, true, true)], true, false).is_empty());
        assert_eq!(parent.current, Some(ids[2]));
        assert!(paint(&mut parent, &refreshed, vec![
            key(Key::Escape, false, false), key(Key::ArrowDown, true, true)], false, true).is_empty());
        assert_eq!(parent.current, Some(ids[1]));
        // Two keys alias Down. Releasing the arrow alone is not directional
        // neutral; the remaining S repeat must not leave the fallback.
        assert!(paint(&mut parent, &refreshed, vec![key(Key::ArrowDown, false, false)], false, false).is_empty());
        assert!(paint(&mut parent, &refreshed, vec![key(Key::S, true, true)], false, false).is_empty());
        assert_eq!(parent.current, Some(ids[1]));
        // Independently fresh Up is allowed, but still-held S stays retired.
        assert!(paint(&mut parent, &refreshed, vec![key(Key::ArrowUp, true, false)], false, true).is_empty());
        assert_eq!(parent.current, Some(ids[0]));
        assert!(paint(&mut parent, &refreshed, vec![key(Key::S, true, true)], false, false).is_empty());
        assert_eq!(parent.current, Some(ids[0]));
        assert!(paint(&mut parent, &refreshed, vec![
            key(Key::ArrowUp, false, false), key(Key::S, false, false)], false, false).is_empty());
        assert!(paint(&mut parent, &refreshed, vec![key(Key::S, true, false)], false, true).is_empty());
        assert_eq!(parent.current, Some(ids[1]));
        assert_eq!(paint(&mut parent, &refreshed, vec![
            key(Key::S, false, false), key(Key::Enter, true, false)], false, false), [ids[1]]);
    }

    #[test]
    fn m49c_keyboard_repeats_after_back_and_missing_row_need_independent_neutral() {
        use egui::{Event, Key, Modifiers, pos2, vec2};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 280.0));
        let ids = [
            Id::new("m49c-opener"), Id::new("m49c-fallback"),
            Id::new("m49c-right"), Id::new("m49c-down"),
        ];
        let a = Rect::from_min_size(pos2(20.0, 20.0), vec2(90.0, 40.0));
        let b = a.translate(vec2(120.0, 0.0));
        let c = b.translate(vec2(0.0, 80.0));
        let key = |key, pressed, repeat| Event::Key {
            key, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        // Both the retained opener and an opener removed during its popup
        // use the same source fence; keep the existing reveal-only fallback.
        for removed in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let opener = if removed { ids[1] } else { ids[0] };
            let mut focus = Focus { current: Some(ids[0]), ..Default::default() };
            let paint = |textures: &mut FrameTextures, focus: &mut Focus, rows: &[(Id, Rect)], events: Vec<Event>, press| {
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let dir = crate::bigpicture::input::keyboard(ui.ctx(), false).into_iter().find_map(|p|
                        if let crate::bigpicture::Press::Move(dir) = p { Some(dir) } else { None });
                    focus.begin(ui, dir, press);
                    for &(id, rect) in rows {
                        if focus.item(ui, id, rect, screen, Place::Page).activated { actions.push(id); }
                    }
                    focus.end(&[opener], ids[2]);
                    assert!(!focus.take_press());
                });
                textures.finish(&mut out);
                actions
            };
            assert!(paint(&mut textures, &mut focus, &[(ids[0], a), (ids[2], b), (ids[3], c)], vec![], false).is_empty());
            focus.pause_frame();
            // Right is held in the old owner while Down provides this return's
            // mapped edge. Neither direction may inherit the visible fallback.
            let mut covered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                events: vec![key(Key::ArrowRight, true, false)], ..Default::default()
            }, |_| {});
            textures.finish(&mut covered);
            let rows = [(opener, a), (ids[2], b), (ids[3], c)];
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowDown, true, false)], true).is_empty());
            assert_eq!(focus.current, Some(opener));
            if removed {
                assert!(paint(&mut textures, &mut focus, &rows, vec![], true).is_empty());
                assert_eq!(focus.current, Some(opener));
            }
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowRight, true, true)], false).is_empty());
            assert_eq!(focus.current, Some(opener));
            // Release only Right: its fresh next press is independent even as
            // physical Down is still held. The old Down repeat stays fenced.
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowRight, false, false)], false).is_empty());
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowRight, true, false)], false).is_empty());
            assert_eq!(focus.current, Some(ids[2]));
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowDown, true, true)], false).is_empty());
            assert_eq!(focus.current, Some(ids[2]));
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowDown, false, false)], false).is_empty());
            assert!(paint(&mut textures, &mut focus, &rows, vec![key(Key::ArrowDown, true, false)], false).is_empty());
            assert_eq!(focus.current, Some(ids[3]));
            assert_eq!(paint(&mut textures, &mut focus, &rows, vec![], true), [ids[3]]);
        }
    }

    #[test]
    fn w47_touch_cancel_never_projects_a_focus_click_or_confirm_cue() {
        use super::super::nav_sound::{self, Cue, PlaybackPolicy};
        use egui::{Event, Modifiers, PointerButton, TouchPhase, pos2, vec2};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let row = Rect::from_min_size(pos2(24.0, 32.0), vec2(180.0, 56.0));
        let point = row.center();
        let id = Id::new("w47-cancelled-touch-row");
        let edge = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(1),
            phase, pos: point, force: None,
        };
        let policy = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(60) };
        for order in [0, 1, 2] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus { current: Some(id), ..Default::default() };
            let (_, cues) = nav_sound::record_test_cues(|| {
                let mut frame = |events: Vec<Event>, activated: bool| {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                        let _owner = nav_sound::input_frame(ui.ctx());
                        nav_sound::set_input_policy(ui.ctx(), policy);
                        focus.begin(ui, None, false);
                        let hit = focus.item(ui, id, row, screen, Place::Page);
                        assert_eq!(hit.activated, activated, "cancel order {order}");
                        if focus.drawer_pointer_blocked {
                            assert!(hit.response.is_none(), "retired pointer cannot expose a Response");
                        }
                    });
                    textures.finish(&mut out);
                };
                frame(vec![], false);
                frame(vec![touch(TouchPhase::Start), Event::PointerMoved(point), edge(true)], false);
                match order {
                    0 => frame(vec![touch(TouchPhase::Cancel), edge(false)], false),
                    1 => frame(vec![edge(false), touch(TouchPhase::Cancel)], false),
                    _ => {
                        frame(vec![touch(TouchPhase::Cancel)], false);
                        frame(vec![], false);
                        frame(vec![edge(false)], false);
                    }
                }
                // A genuinely new pointer contact can still activate normally.
                frame(vec![Event::PointerMoved(point), edge(true)], false);
                frame(vec![edge(false)], true);
            });
            assert_eq!(cues, [Cue::Confirm]);
        }
    }

    #[test]
    fn w52_focus_lost_or_gone_contact_cannot_click_after_return_but_fresh_tap_can() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let row = Rect::from_min_size(pos2(30.0, 35.0), vec2(160.0, 45.0));
        let point = row.center();
        let old = Id::new("w52-retired-old");
        let new = Id::new("w52-retired-new");
        let edge = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for boundary in [Event::PointerGone, Event::WindowFocused(false)] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus { current: Some(old), ..Default::default() };
            let mut run = |focus: &mut Focus, id, events: Vec<Event>, press, expected| {
                let mut actual = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let hit = focus.item(ui, id, row, screen, Place::Page);
                    actual.push((hit.activated, focus.drawer_pointer_blocked,
                        hit.response.is_some(), hit.response.as_ref().is_some_and(|r|
                            r.is_pointer_button_down_on())));
                });
                textures.finish(&mut out);
                assert!(!actual.is_empty());
                assert_eq!(actual.iter().filter(|hit| hit.0).count(), usize::from(expected));
                assert!(actual.iter().all(|hit| !hit.1 || !hit.2));
                (actual[0].1, actual.iter().any(|hit| hit.3))
            };
            run(&mut focus, old, vec![], false, false);
            run(&mut focus, old, vec![Event::PointerMoved(point), edge(true)], false, false);
            run(&mut focus, old, vec![boundary.clone()], true, false);
            // B or a modal leaves the old logical owner; a neutral raw
            // frame is not proof that the physical primary up was consumed.
            focus.pause_frame();
            focus.current = Some(new);
            run(&mut focus, new, vec![Event::WindowFocused(true)], false, false);
            run(&mut focus, new, vec![], false, false);
            assert_eq!(run(&mut focus, new, vec![edge(false)], true, false), (true, false));
            assert!(!focus.pointer_return_fence, "delivered old up drains the fence, not the frame guard");
            assert!(focus.pointer_registration_only, "retired release has no Response but keeps real hit geometry");
            assert_eq!(run(&mut focus, new, vec![Event::PointerMoved(point), edge(true)], false, false),
                (false, true), "immediately following raw down must own the actual row");
            run(&mut focus, new, vec![edge(false)], false, true);
            run(&mut focus, new, vec![], false, false);
        }
    }

    #[test]
    fn m46n_held_navigation_popup_release_and_back_keep_the_drawer_bookmark() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 220.0));
        let ids = [Id::unique("m46n-before"), Id::unique("m46n-opener")];
        let rows = [
            Rect::from_min_size(pos2(16.0, 36.0), vec2(170.0, 32.0)),
            Rect::from_min_size(pos2(16.0, 98.0), vec2(170.0, 32.0)),
        ];
        let edge = |pressed| Event::PointerButton {
            pos: rows[1].center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let draw = |focus: &mut Focus, scroll: &mut Scroller, dir, press, events: Vec<Event>| {
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.begin_drawer(ui, dir, press, |_| false, false);
                for (&id, &rect) in ids.iter().zip(&rows) {
                    if focus.item(ui, id, rect, screen, Place::Page).activated { hits.push(id); }
                }
                focus.end(&ids, ids[0]);
                scroll.follow_drawer(focus, screen, false);
                assert!(!focus.take_press(), "no second action after row registration");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            hits
        };
        let mut parent = Focus { current: Some(ids[0]), ..Default::default() };
        let mut scroll = Scroller { pos: 48.0, target: 48.0, ..Default::default() };
        assert!(draw(&mut parent, &mut scroll, None, false, vec![]).is_empty());
        assert!(draw(&mut parent, &mut scroll, Some(Dir::Down), false, vec![]).is_empty());
        assert!(draw(&mut parent, &mut scroll, Some(Dir::Down), false, vec![]).is_empty());
        assert_eq!(parent.current, Some(ids[1]));
        assert!(draw(&mut parent, &mut scroll, None, false,
            vec![Event::PointerMoved(rows[1].center()), edge(true)]).is_empty());
        let bookmark = (parent.current, scroll.pos, scroll.root_drawer_bookmark_target());
        assert_eq!(bookmark, (Some(ids[1]), 48.0, 48.0));

        // The cover keeps the logical opener while its independently mounted
        // Focus reuses the same IDs/geometry. A release from before the cover
        // cannot authorize the popup's first row or a coincident confirm.
        parent.pause_frame();
        let mut popup = Focus { current: Some(ids[1]), ..Default::default() };
        let mut popup_scroll = Scroller::default();
        assert!(draw(&mut popup, &mut popup_scroll, None, true, vec![edge(false)]).is_empty());
        assert_eq!(popup.current, Some(ids[1]));
        assert!(draw(&mut popup, &mut popup_scroll, Some(Dir::Up), false, vec![]).is_empty());
        assert_eq!(popup.current, Some(ids[0]), "fresh input stays local to the popup");
        assert_eq!(draw(&mut popup, &mut popup_scroll, None, true, vec![]), [ids[0]]);

        // B is consumed by the parent router. The restored Focus sees the
        // residual directional/confirm batch during its first live paint.
        // It must not move the scroll bookmark or spend a confirmation.
        assert!(draw(&mut parent, &mut scroll, Some(Dir::Up), true, vec![]).is_empty());
        assert_eq!((parent.current, scroll.pos, scroll.root_drawer_bookmark_target()), bookmark);
        assert!(draw(&mut parent, &mut scroll, Some(Dir::Up), false, vec![]).is_empty());
        assert_eq!(parent.current, Some(ids[1]), "old return repeat is not fresh");
        assert!(draw(&mut parent, &mut scroll, None, false, vec![]).is_empty());
        assert_eq!(draw(&mut parent, &mut scroll, None, true, vec![]), [ids[1]]);
        assert_eq!((parent.current, scroll.pos, scroll.root_drawer_bookmark_target()), bookmark);
    }

    #[test]
    fn w52_new_popup_owner_cannot_inherit_same_frame_release_or_confirm() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let row = Rect::from_min_size(pos2(30.0, 40.0), vec2(180.0, 45.0));
        // Both layers deliberately reuse the logical control ID and location.
        let id = Id::new("w52-reused-popup-row");
        let edge = |pressed| Event::PointerButton {
            pos: row.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut old = Focus { current: Some(id), ..Default::default() };
        for events in [vec![], vec![Event::PointerMoved(row.center()), edge(true)]] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                old.begin(ui, None, false);
                assert!(!old.item(ui, id, row, screen, Place::Page).activated);
            });
            textures.finish(&mut out);
        }
        old.pause_frame();
        let mut popup = Focus { current: Some(id), ..Default::default() };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events: vec![edge(false)], ..Default::default() }, |ui| {
            // Opening owner sees an orphaned up and competing flattened A.
            // Repeat painting this exact frame is still not an authorization.
            for _ in 0..2 {
                popup.begin(ui, None, true);
                let hit = popup.item(ui, id, row, screen, Place::Page);
                assert!(!hit.activated && hit.response.is_none());
                assert!(popup.drawer_pointer_blocked);
            }
        });
        textures.finish(&mut out);
        for (events, expected) in [(vec![edge(true)], false), (vec![edge(false)], true)] {
            let mut activated = 0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                popup.begin(ui, None, false);
                activated += usize::from(popup.item(ui, id, row, screen, Place::Page).activated);
            });
            textures.finish(&mut out);
            assert_eq!(activated, usize::from(expected), "fresh independent gesture");
        }
    }

    #[test]
    fn w52_drawer_first_touch_after_momentum_holds_visible_scroll_and_single_action() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase, MouseWheelSource, pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
        let row = Rect::from_min_size(pos2(30.0, 35.0), vec2(160.0, 45.0));
        let point = row.center();
        let id = Id::new("w52-momentum-fresh-row");
        let edge = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let momentum = Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 15.0), phase: TouchPhase::Move, source: MouseWheelSource::Momentum,
            modifiers: Modifiers::NONE };
        let mut focus = Focus { current: Some(id), ..Default::default() };
        let mut scroll = Scroller { pos: 100.0, target: 200.0, ..Default::default() };
        let mut run = |events: Vec<Event>, press, expected, scroll_check| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                let blocked = scroll.drawer_gesture(ui, &mut focus, screen, true);
                let hit = focus.item(ui, id, row, screen, Place::Page);
                assert_eq!(hit.activated, expected);
                assert!(!blocked);
                if scroll_check {
                    assert_eq!(scroll.pos, 100.0);
                    assert_eq!(scroll.target, 100.0);
                    // Repaint/helper repetition of the same frame must not
                    // re-consume down or transform old momentum into a drag.
                    focus.begin(ui, None, true);
                    assert!(!scroll.drawer_gesture(ui, &mut focus, screen, true));
                    assert!(!focus.item(ui, id, row, screen, Place::Page).activated);
                }
            });
            textures.finish(&mut out);
        };
        run(vec![], false, false, false);
        run(vec![momentum, Event::PointerMoved(point), edge(true)], true, false, true);
        run(vec![edge(false)], false, true, false);
    }

    #[test]
    fn w52_menu_slow_contact_does_not_steal_focus_or_restart_wheel_after_actual_row_pass() {
        use egui::{Event, Modifiers, PointerButton,pos2,vec2};
        for (hz,scale) in [(60.0,0.85),(120.0,1.0),(60.0,1.25),(120.0,1.5)] {
            for reduced in [false,true] {
                let ctx=egui::Context::default();
                let mut textures=FrameTextures::default();
                super::super::paint::set_reduced_motion_ctx(&ctx,reduced);
                let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(430.0*scale,310.0*scale));
                let a=Id::new("gdm-a");
                let b=Id::new("gdm-b");
                let row_a=Rect::from_min_size(pos2(30.0*scale,40.0*scale),vec2(170.0,42.0)*scale);
                let row_b=row_a.translate(vec2(0.0,46.0*scale));
                let p=row_b.center();
                let edge=|pos,pressed| Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
                let mut focus=Focus{current:Some(a),..Default::default()};
                let mut scroll=Scroller{pos:100.0,target:100.0,..Default::default()};
                let mut time=1.0;
                let mut run=|events:Vec<Event>,dir:Option<Dir>,press:bool,expected_focus:Id,
                    expected_activation:Option<Id>,blocked_expected:bool,hold:bool,late_wheel:f32,dt:f64| {
                    time += dt;
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,
                        time:Some(time),predicted_dt:dt as f32,..Default::default()},|ui| {
                        focus.begin_drawer(ui,dir,press,|_|false,false);
                        let blocked=scroll.drawer_gesture(ui,&mut focus,screen,true);
                        assert_eq!(blocked,blocked_expected);
                        let painted=scroll.pos;
                        // Real row paint then late wheel/focus-follow and step.
                        let offset=vec2(0.0,100.0-painted);
                        let first=focus.item(ui,a,row_a.translate(offset),screen,Place::Page);
                        let second=focus.item(ui,b,row_b.translate(offset),screen,Place::Page);
                        assert_eq!(focus.current,Some(expected_focus));
                        assert_eq!(first.activated,expected_activation==Some(a));
                        assert_eq!(second.activated,expected_activation==Some(b));
                        assert_eq!(focus.reader_visible_focus(ui.ctx()),Some(expected_focus));
                        scroll.target += late_wheel;
                        scroll.follow_drawer(&focus,screen,late_wheel!=0.0);
                        scroll.clamp(600.0,screen.height());
                        let moving=scroll.step(ui);
                        if hold {
                            assert!(!moving);
                            assert_eq!(scroll.pos,painted);
                            assert_eq!(scroll.target,painted);
                        }
                    });
                    textures.finish(&mut out);
                };
                let dt=1.0/hz;
                run(vec![],None,false,a,None,false,false,0.0,dt);
                // Activate the previous real hit registry and let ordinary
                // hover gain eligibility before the first slow contact.
                run(vec![],None,false,a,None,false,false,0.0,1.0);
                run(vec![Event::PointerMoved(p),edge(p,true)],None,false,a,None,false,true,24.0,dt);
                for dy in [1.25,2.5,3.75,5.0,6.25,7.5] {
                    run(vec![Event::PointerMoved(p+vec2(0.0,dy))],None,false,a,None,false,true,9.0,dt);
                }
                run(vec![Event::PointerMoved(p+vec2(0.0,9.0))],None,false,a,None,true,true,12.0,dt*4.0);
                // Real D-pad may move ownership; the old contact cannot
                // continue to scroll or confirm on its eventual up.
                run(vec![Event::PointerMoved(p+vec2(0.0,11.0))],Some(Dir::Down),false,b,None,true,false,19.0,dt);
                run(vec![edge(p+vec2(0.0,11.0),false)],None,false,b,None,true,true,10.0,dt);
                // First independently delivered controller A is not eaten
                // by an old drag's release or by the reduced-motion branch.
                run(vec![],None,true,b,Some(b),false,false,0.0,dt);
            }
        }
    }

    #[test]
    fn w52_drawer_replacement_same_position_and_changed_geometry_cannot_inherit_contact() {
        use egui::{Event,Modifiers,PointerButton,pos2,vec2};
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(420.0,320.0));
        let row=Rect::from_min_size(pos2(22.0,35.0),vec2(180.0,54.0));
        let other=row.translate(vec2(0.0,90.0));
        let p=row.center();
        let original=Id::new("old drawer row");
        let replaced=Id::new("new drawer row");
        let anchor=Id::new("other focused row");
        let edge=|pressed| Event::PointerButton{pos:p,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let mut focus=Focus{current:Some(anchor),..Default::default()};
        let mut scroll=Scroller::default();
        let mut run=|events:Vec<Event>,id:Id,box_rect:Rect,expected:Option<Id>| {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui| {
                focus.begin_drawer(ui,None,false,|_|false,false);
                assert!(!scroll.drawer_gesture(ui,&mut focus,screen,true));
                let hit=focus.item(ui,id,box_rect,screen,Place::Page);
                let fixed=focus.item(ui,anchor,other,screen,Place::Page);
                assert_eq!(hit.activated,expected==Some(id));
                assert!(!fixed.activated);
                assert_eq!(focus.current,Some(expected.unwrap_or(anchor)));
            });
            textures.finish(&mut out);
        };
        run(vec![],original,row,None);
        run(vec![Event::PointerMoved(p),edge(true)],original,row,None);
        run(vec![],replaced,row,None);
        run(vec![edge(false)],replaced,row,None);
        // The next truly new down binds the replacement's own real hit.
        run(vec![edge(true)],replaced,row,None);
        let moved=row.translate(vec2(0.0,3.0));
        run(vec![edge(false)],replaced,moved,None);
        run(vec![edge(true)],replaced,moved,None);
        run(vec![edge(false)],replaced,moved,Some(replaced));
    }

    #[test]
    fn w52_drawer_owner_replacement_drains_old_drag_then_first_fresh_tap() {
        use egui::{Event,Modifiers,PointerButton,pos2,vec2};
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(420.0,320.0));
        let row=Rect::from_min_size(pos2(25.0,35.0),vec2(180.0,54.0));
        let p=row.center();
        let old=Id::new("old owner row");
        let new=Id::new("new owner row");
        let anchor=Id::new("stable owner opener");
        let edge=|pos,pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let mut focus=Focus{current:Some(anchor),..Default::default()};
        let mut scroll=Scroller{pos:70.0,target:70.0,..Default::default()};
        let mut run=|events:Vec<Event>,id:Id,owner_changed:bool,blocked:bool,picked:bool| {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui| {
                focus.begin_drawer(ui,None,false,|_|false,false);
                if owner_changed { focus.retire_drawer_pointer_for_repaint(); }
                assert_eq!(scroll.drawer_gesture(ui,&mut focus,screen,true),blocked);
                assert_eq!(scroll.pos,70.0,"retired contact cannot move the new owner's list");
                let hit=focus.item(ui,id,row,screen,Place::Page);
                focus.item(ui,anchor,row.translate(vec2(0.0,90.0)),screen,Place::Page);
                assert_eq!(hit.activated,picked);
                assert_eq!(focus.current,Some(if picked {id}else{anchor}));
            });
            textures.finish(&mut out);
        };
        run(vec![],old,false,false,false);
        run(vec![Event::PointerMoved(p),edge(p,true)],old,false,false,false);
        // This is the actual retirement-before-row-paint order used by
        // MainMenuSelection when the running-game owner changes.
        run(vec![Event::PointerMoved(p+vec2(0.0,25.0))],new,true,true,false);
        run(vec![edge(p+vec2(0.0,25.0),false)],new,false,true,false);
        run(vec![Event::PointerMoved(p),edge(p,true)],new,false,false,false);
        run(vec![edge(p,false)],new,false,false,true);
    }

    #[test]
    fn w41_same_frame_pointer_and_controller_have_one_focus_action_in_either_order() {
        use super::super::nav_sound::{self, Cue, PlaybackPolicy};
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let a = Id::new("w41-row-a");
        let b = Id::new("w41-row-b");
        let ra = Rect::from_min_size(pos2(30.0, 40.0), vec2(180.0, 45.0));
        let rb = Rect::from_min_size(pos2(30.0, 130.0), vec2(180.0, 45.0));
        let pointer = |pressed| Event::PointerButton {
            pos: rb.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE
        };
        let policy = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(50) };
        for rows in [[(a, ra), (b, rb)], [(b, rb), (a, ra)]] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus { current: Some(a), ..Default::default() };
            let (_, cues) = nav_sound::record_test_cues(|| {
                for (time, events, press) in [
                    (1.0, vec![], false),
                    (1.05, vec![Event::PointerMoved(rb.center()), pointer(true)], false),
                    (1.10, vec![pointer(false)], true),
                ] {
                    let mut admitted = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                        events, ..Default::default() }, |ui| {
                        let _frame = nav_sound::input_frame(ui.ctx());
                        nav_sound::set_input_policy(ui.ctx(), policy);
                        focus.begin(ui, None, press);
                        for (id, rect) in rows {
                            if focus.item(ui, id, rect, screen, Place::Page).activated { admitted.push(id); }
                        }
                        focus.end(&[a], a);
                        if press {
                            // Repeat of the same input frame, after the
                            // clicked row has been drawn, is not new A/dir.
                            focus.begin(ui, Some(Dir::Up), true);
                            for (id, rect) in rows {
                                assert!(!focus.item(ui, id, rect, screen, Place::Page).activated);
                            }
                            assert_eq!(focus.last_dir, None);
                            assert_eq!(focus.current, Some(b));
                        }
                    });
                    textures.finish(&mut out);
                    assert_eq!(admitted, if press { vec![b] } else { vec![] });
                }
                // A genuinely new directional frame remains responsive.
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.2),
                    events: vec![Event::PointerMoved(rb.center() + vec2(3.0, 1.0))],
                    ..Default::default() }, |ui| {
                    focus.begin(ui, Some(Dir::Up), false);
                    for (id, rect) in rows { focus.item(ui, id, rect, screen, Place::Page); }
                    assert_eq!(focus.current, Some(a));
                });
                textures.finish(&mut out);
            });
            assert_eq!(cues, [Cue::Confirm]);
        }
    }

    #[test]
    fn w41_paused_parent_rebaselines_pointer_and_restored_logical_anchor() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let a = Id::new("w41-return-a");
        let b = Id::new("w41-return-b");
        let restored = Id::new("w41-return-newly-painted");
        let ra = Rect::from_min_size(pos2(20.0, 30.0), vec2(170.0, 50.0));
        let rb = Rect::from_min_size(pos2(20.0, 120.0), vec2(170.0, 50.0));
        let rc = Rect::from_min_size(pos2(20.0, 230.0), vec2(170.0, 50.0));
        let press = |pressed| Event::PointerButton { pos: ra.center(),
            button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let raw = |time, events| egui::RawInput { time: Some(time),
            screen_rect: Some(screen), events, ..Default::default() };
        let mut focus = Focus { current: Some(b), ..Default::default() };
        let mut out = ctx.run_ui(raw(1.0, vec![Event::PointerMoved(pos2(350.0, 250.0))]), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, a, ra, screen, Place::Page);
            focus.item(ui, b, rb, screen, Place::Page);
        });
        textures.finish(&mut out);
        focus.pause_frame();
        // Only the child draws while the pointer moves over the old top row.
        let mut out = ctx.run_ui(raw(2.0, vec![Event::PointerMoved(ra.center())]), |_ui| {});
        textures.finish(&mut out);
        let mut out = ctx.run_ui(raw(2.1, vec![]), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, a, ra, screen, Place::Page);
            focus.item(ui, b, rb, screen, Place::Page);
            assert_eq!(focus.current, Some(b));
            assert!(!focus.by_pointer);
        });
        textures.finish(&mut out);

        let mut out = ctx.run_ui(raw(3.0, vec![press(true)]), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, a, ra, screen, Place::Page);
            focus.item(ui, b, rb, screen, Place::Page);
        });
        textures.finish(&mut out);
        focus.current = Some(b);
        focus.by_pointer = false;
        focus.pause_frame();
        let mut out = ctx.run_ui(raw(3.1, vec![press(false)]), |ui| {
            focus.begin(ui, None, false);
            assert!(!focus.item(ui, a, ra, screen, Place::Page).activated);
            assert!(!focus.item(ui, b, rb, screen, Place::Page).activated);
            assert_eq!(focus.current, Some(b));
        });
        textures.finish(&mut out);
        focus.pause_frame();
        focus.current = Some(restored);
        let mut out = ctx.run_ui(raw(3.2, vec![]), |ui| {
            focus.begin(ui, Some(Dir::Down), true);
            for (id, rect) in [(a, ra), (b, rb), (restored, rc)] {
                assert!(!focus.item(ui, id, rect, screen, Place::Page).activated);
            }
            focus.end(&[a], a);
            assert_eq!(focus.current, Some(restored));
            assert!(focus.moved);
            assert_eq!(focus.last_dir, None);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(raw(3.3, vec![]), |ui| {
            focus.begin(ui, Some(Dir::Up), false);
            for (id, rect) in [(a, ra), (b, rb), (restored, rc)] {
                focus.item(ui, id, rect, screen, Place::Page);
            }
            assert_eq!(focus.current, Some(b));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w51_final_discarded_focus_paint_keeps_fresh_tap_without_replaying_confirm() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        for restore in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0));
            let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(170.0, 50.0));
            let id = Id::new("w51-returned-focus");
            let mut focus = Focus { current: Some(id), ..Default::default() };
            let raw = |time, events| egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            };
            let edge = |pressed| Event::PointerButton {
                pos: rect.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut out = ctx.run_ui(raw(1.0, vec![]), |ui| {
                focus.begin(ui, None, false);
                focus.item(ui, id, rect, screen, Place::Page);
            });
            textures.finish(&mut out);
            if restore {
                focus.pause_frame();
                let mut out = ctx.run_ui(raw(2.0, vec![]), |_ui| {});
                textures.finish(&mut out);
            }
            let mut passes = 0;
            let mut activated = 0;
            // Actual two-pass frame, including neutral return from a covering
            // modal. Repeating a pad confirm cannot activate the row again.
            let mut out = ctx.run_ui(raw(3.0, vec![]), |ui| {
                focus.begin(ui, None, true);
                let hit = focus.item(ui, id, rect, screen, Place::Page);
                activated += usize::from(hit.activated);
                if passes == 0 {
                    ui.ctx().request_discard("synthetic final focus repaint");
                } else {
                    assert!(!hit.activated);
                    assert!(hit.response.is_none(), "paint-only pass cannot expose a response");
                    assert!(focus.pointer_registration_only, "active final geometry must be registered");
                }
                passes += 1;
            });
            textures.finish(&mut out);
            assert_eq!(passes, 2);
            assert_eq!(activated, usize::from(!restore));
            assert_eq!(focus.current, Some(id));
            // The very next genuine down must hit that final pass's widget;
            // an extra neutral paint would conceal the missing registration.
            let mut out = ctx.run_ui(raw(4.0, vec![Event::PointerMoved(rect.center()), edge(true)]), |ui| {
                focus.begin(ui, None, false);
                let hit = focus.item(ui, id, rect, screen, Place::Page);
                assert!(!hit.activated);
                assert!(hit.response.is_some_and(|r| r.is_pointer_button_down_on()));
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(raw(4.1, vec![edge(false)]), |ui| {
                focus.begin(ui, None, false);
                let hit = focus.item(ui, id, rect, screen, Place::Page);
                assert!(hit.activated, "first new contact after repaint owns exactly one action");
                assert!(!focus.take_press());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w51_repeated_paint_does_not_override_explicit_pointer_owner_suppression() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let rect = Rect::from_min_size(egui::pos2(20.0, 30.0), egui::vec2(170.0, 50.0));
        let id = Id::new("w51-blocked-owner");
        let mut focus = Focus { current: Some(id), ..Default::default() };
        let mut passes = 0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            if passes == 0 {
                // A scroll gesture or foreground owner suppresses generic
                // focus interaction in the original paint.
                focus.suppress_drawer_pointer();
                ui.ctx().request_discard("synthetic blocked focus repaint");
            }
            let hit = focus.item(ui, id, rect, screen, Place::Page);
            assert!(!hit.activated && hit.response.is_none());
            assert!(!focus.pointer_registration_only);
            passes += 1;
        });
        textures.finish(&mut out);
        assert_eq!(passes, 2);
        assert_eq!(focus.current, Some(id));
    }

    #[test]
    fn focus_ring_spring_snaps_with_reduced_motion_and_glides_when_disabled() {
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let a = Id::unique("spring-a");
        let b = Id::unique("spring-b");
        let ra = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(100.0, 50.0));
        let rb = Rect::from_min_size(egui::pos2(220.0, 160.0), egui::vec2(100.0, 50.0));

        // 1. Reduced motion == true: snaps in 1 frame with zero animation frames.
        let ctx_rm = egui::Context::default();
        let mut textures_rm = FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx_rm, true);
        let mut focus_rm = Focus { current: Some(a), ..Default::default() };
        let mut out = ctx_rm.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
            focus_rm.begin(ui, None, false);
            focus_rm.item(ui, a, ra, screen, Place::Page);
            focus_rm.item(ui, b, rb, screen, Place::Page);
            focus_rm.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
        });
        textures_rm.finish(&mut out);
        let mut out = ctx_rm.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.016), ..Default::default() }, |ui| {
            focus_rm.begin(ui, Some(Dir::Down), false);
            focus_rm.item(ui, a, ra, screen, Place::Page);
            focus_rm.item(ui, b, rb, screen, Place::Page);
            focus_rm.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
        });
        textures_rm.finish(&mut out);
        assert_eq!(focus_rm.current, Some(b));
        assert!(!focus_rm.ring_spring.is_animating());
        assert_eq!(focus_rm.ring_spring.rect(), Some(rb));

        // 2. Reduced motion == false: eases smoothly toward target over intermediate frames.
        let ctx_smooth = egui::Context::default();
        let mut textures_smooth = FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx_smooth, false);
        let mut focus_sm = Focus { current: Some(a), ..Default::default() };
        let mut out = ctx_smooth.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
            focus_sm.begin(ui, None, false);
            focus_sm.item(ui, a, ra, screen, Place::Page);
            focus_sm.item(ui, b, rb, screen, Place::Page);
            focus_sm.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
        });
        textures_smooth.finish(&mut out);
        let mut out = ctx_smooth.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.016),
                ..Default::default()
            },
            |ui| {
                focus_sm.begin(ui, Some(Dir::Down), false);
                focus_sm.item(ui, a, ra, screen, Place::Page);
                focus_sm.item(ui, b, rb, screen, Place::Page);
                focus_sm.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
            },
        );
        textures_smooth.finish(&mut out);
        assert_eq!(focus_sm.current, Some(b));
        assert!(focus_sm.ring_spring.is_animating());
        let mid = focus_sm.ring_spring.rect().expect("mid rect");
        assert!(mid.center().x > ra.center().x && mid.center().x < rb.center().x);
        assert!(mid.center().y > ra.center().y && mid.center().y < rb.center().y);
    }

    #[test]
    fn pause_frame_clears_transient_input_and_preserves_focus() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 200.0));
        let id = Id::unique("keep-focus");
        let mut focus = Focus { current: Some(id), ..Default::default() };
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, id, screen, screen, Place::Page);
        });
        textures.finish(&mut output);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, Some(Dir::Right), true);
            focus.item(ui, id, screen, screen, Place::Page);
            assert_eq!(focus.last_dir, Some(Dir::Right));
            focus.pause_frame();
        });
        textures.finish(&mut output);
        assert_eq!(focus.current, Some(id));
        assert_eq!(focus.last_dir, None);
        assert!(!focus.moved);
        assert!(focus.items.is_empty());
    }

    #[test]
    fn w38_covered_background_cannot_replace_opener_or_replay_resume_input() {
        for skin in RING_FIXTURE_SKINS {
            let ctx = ring_fixture_context(skin);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
            let origin=Id::unique("w38-origin");
            let other=Id::unique("w38-other");
            let covered=Id::unique("w38-hidden");
            let at=|y| Rect::from_min_size(egui::pos2(20.0,y),egui::vec2(120.0,40.0));
            let mut focus=Focus { current:Some(origin), ..Default::default() };
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() },|ui| {
                focus.begin(ui,None,false);
                focus.item(ui,origin,at(30.0),screen,Place::Page);
                focus.item(ui,other,at(100.0),screen,Place::Page);
                focus.mark_steppable(origin);
                focus.end(&[origin],other);
            });
            textures.finish(&mut out);
            for _ in 0..2 {
                focus.pause_frame();
                let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                    let hit=focus.item(ui,covered,at(30.0),screen,Place::Page);
                    assert!(!hit.activated && hit.response.is_none());
                    focus.mark_steppable(covered);
                    assert!(!focus.end(&[covered],covered));
                    assert_eq!(focus.current,Some(origin));
                });
                textures.finish(&mut out);
                assert!(focus.was_steppable(origin));
                assert!(!focus.was_steppable(covered));
            }
            // The first exposed pass receives a held/repeated direction plus
            // confirm. The opener is still registered, but entirely clipped.
            let clipped=at(320.0);
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                focus.begin(ui,Some(Dir::Down),true);
                assert!(!focus.controller_press_on(origin));
                assert!(focus.last_dir.is_none());
                assert!(!focus.item(ui,origin,clipped,screen,Place::Page).activated);
                assert!(!focus.item(ui,other,at(100.0),screen,Place::Page).activated);
                assert!(!focus.end(&[other],other));
                assert_eq!(focus.current,Some(origin));
                assert!(focus.moved,"restore must reveal the logical opener");
                assert!(!focus.take_press());
            });
            textures.finish(&mut out);
            // A later frame can still be scrolling; a fresh edge then is
            // reveal-only, not an activation of the clipped opener.
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                focus.begin(ui,None,true);
                assert!(!focus.item(ui,origin,clipped,screen,Place::Page).activated);
                assert!(focus.moved);
                assert!(!focus.take_press());
            });
            textures.finish(&mut out);
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                focus.begin(ui,None,true);
                assert!(!focus.item(ui,origin,at(30.0),screen,Place::Page).activated);
                assert_eq!(focus.current,Some(origin));
            });
            textures.finish(&mut out);
            // Once actually revealed in a prior pass, fresh A retains its action.
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                focus.begin(ui,None,true);
                assert!(focus.item(ui,origin,at(30.0),screen,Place::Page).activated);
                assert!(!focus.item(ui,other,at(100.0),screen,Place::Page).activated);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w46_new_page_fallback_needs_focused_reveal_then_a_fresh_confirm() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 240.0));
        let visible = Rect::from_min_size(egui::pos2(24.0, 36.0), egui::vec2(180.0, 42.0));
        let clipped = visible.translate(egui::vec2(0.0, 300.0));
        let row = Id::new("w46-route-fallback");
        let other = Id::new("w46-missing-fallback");

        for place in [Place::Page, Place::Bar] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let raw = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut focus = Focus::default();
            focus.clear_page_geometry();
            // The real page registers before end() chooses its initial focus.
            let mut out = ctx.run_ui(raw(), |ui| {
                focus.begin(ui, None, true);
                let hit = focus.item(ui, row, visible, screen, place);
                assert!(!hit.activated && !hit.focused);
                assert!(focus.end(&[row], other));
                assert_eq!(focus.current, Some(row));
            });
            textures.finish(&mut out);

            // Registration while clipped cannot reveal the fallback. Its first
            // visible focused paint only reveals, even with a simultaneous A.
            // Nor can that A leak into the next frame without a fresh edge.
            for (rect, press, activates) in [
                (clipped, true, false),
                (visible, true, false),
                (visible, false, false),
                (visible, true, true),
            ] {
                let mut out = ctx.run_ui(raw(), |ui| {
                    focus.begin(ui, None, press);
                    let hit = focus.item(ui, row, rect, screen, place);
                    assert!(hit.focused);
                    assert_eq!(hit.activated, activates);
                    assert!(!focus.take_press());
                    assert!(!focus.end(&[row], other));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w38_controller_direction_retires_competing_pointer_contact_through_release() {
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(320.0,240.0));
        let a=Id::unique("w38-mixed-a");
        let b=Id::unique("w38-mixed-b");
        let ra=Rect::from_min_size(egui::pos2(20.0,20.0),egui::vec2(180.0,40.0));
        let rb=ra.translate(egui::vec2(0.0,80.0));
        let edge=|pressed| egui::Event::PointerButton {pos:ra.center(),button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let mut focus=Focus {current:Some(a),..Default::default()};
        for (tick,events,dir,press,expected,blocked,active) in [
            (1.0,vec![],None,false,a,false,false),
            (2.0,vec![egui::Event::PointerMoved(ra.center()),edge(true)],Some(Dir::Down),true,b,true,false),
            (2.1,vec![edge(false)],None,false,b,true,false),
            (2.2,vec![],None,true,b,false,true),
            (3.0,vec![edge(true)],None,false,b,false,false),
            (3.1,vec![edge(false)],None,false,a,false,true),
        ] {
            let mut out=ctx.run_ui(egui::RawInput {time:Some(tick),screen_rect:Some(screen),events,..Default::default()},|ui| {
                focus.begin(ui,dir,press);
                let first=focus.item(ui,a,ra,screen,Place::Page);
                let second=focus.item(ui,b,rb,screen,Place::Page);
                assert_eq!(first.response.is_none(),blocked);
                assert_eq!(second.response.is_none(),blocked);
                assert_eq!(first.activated,active&&expected==a,"frame {tick}");
                assert_eq!(second.activated,active&&expected==b,"frame {tick}");
                focus.end(&[a],b);
                assert_eq!(focus.current,Some(expected),"frame {tick}");
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w38_nonpositive_registration_cannot_keep_or_activate_focus() {
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(320.0,240.0));
        let gone=Id::unique("w38-invalid");
        let real=Id::unique("w38-real");
        let mut focus=Focus {current:Some(gone),..Default::default()};
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
            focus.begin(ui,None,true);
            assert!(!focus.item(ui,gone,Rect::from_min_size(egui::pos2(10.0,10.0),egui::Vec2::ZERO),screen,Place::Page).activated);
            assert!(!focus.exists(gone));
            assert!(!focus.item(ui,real,screen,screen,Place::Page).activated);
            assert!(!focus.take_press());
            assert!(focus.end(&[real],real));
            assert_eq!(focus.current,Some(real));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn touch_tap_recovers_visible_gamepad_focus_on_very_next_directional_input() {
        for skin in RING_FIXTURE_SKINS {
            touch_tap_recovers_visible_gamepad_focus_on_very_next_directional_input_for_skin(skin);
        }
    }

    fn touch_tap_recovers_visible_gamepad_focus_on_very_next_directional_input_for_skin(skin: Option<ActiveSkin>) {
        let ctx = ring_fixture_context(skin);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let top = Id::unique("touch-top");
        let bottom = Id::unique("touch-bottom");
        let top_rect = Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(200.0, 50.0));
        let bottom_rect = Rect::from_min_size(egui::pos2(40.0, 120.0), egui::vec2(200.0, 50.0));
        let mut focus = Focus { current: Some(bottom), ..Default::default() };

        // Frame 1: initial layout establishes pointer baseline past the 0.6s open guard.
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.0),
                events: vec![egui::Event::PointerMoved(egui::pos2(350.0, 260.0))],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                focus.item(ui, top, top_rect, screen, Place::Page);
                focus.item(ui, bottom, bottom_rect, screen, Place::Page);
            },
        );
        textures.finish(&mut out);
        assert_eq!(focus.current, Some(bottom));

        // Frame 2a: touch/pointer down on `top`.
        let tap_pos = top_rect.center();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                events: vec![
                    egui::Event::PointerMoved(tap_pos),
                    egui::Event::PointerButton {
                        pos: tap_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                focus.item(ui, top, top_rect, screen, Place::Page);
                focus.item(ui, bottom, bottom_rect, screen, Place::Page);
            },
        );
        textures.finish(&mut out);

        // Frame 2b: touch/pointer release activates `top` and focuses it.
        let mut tapped = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.05),
                events: vec![egui::Event::PointerButton {
                    pos: tap_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                tapped = focus.item(ui, top, top_rect, screen, Place::Page).activated;
                focus.item(ui, bottom, bottom_rect, screen, Place::Page);
            },
        );
        textures.finish(&mut out);
        assert!(tapped);
        assert_eq!(focus.current, Some(top));
        assert!(!focus.by_pointer);

        // Frame 3: very next D-pad Down arrives alongside finger-lift pointer jitter (>1px)
        // still over `top`. Directional input must move directly to `bottom` on the first press
        // and paint a visible focus ring around `bottom` without snapping back to `top`.
        let jitter_pos = tap_pos + egui::vec2(4.0, 2.0);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.1),
                events: vec![egui::Event::PointerMoved(jitter_pos)],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, Some(Dir::Down), false);
                focus.item(ui, top, top_rect, screen, Place::Page);
                focus.item(ui, bottom, bottom_rect, screen, Place::Page);
                focus.paint_ring(ui, &Theme::default(), 1.0, 10.0, screen);
            },
        );
        textures.finish(&mut out);
        assert_eq!(focus.current, Some(bottom));
        assert!(!focus.by_pointer);
        assert!(focus.moved);
        let ring_rects: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(rect.rect),
            _ => None,
        }).collect();
        if skin == Some(ActiveSkin::AuroraDefault) {
            assert_eq!(ring_rects.len(), 6);
            assert_eq!(ring_rects.last().unwrap().center(), bottom_rect.center());
        } else {
            assert_steam_focus_outline(&out, &focus, bottom_rect, screen);
        }
    }

    #[test]
    fn stale_focus_after_touch_recovers_to_page_item_on_first_direction_and_clears_pointer_flag() {
        for skin in RING_FIXTURE_SKINS {
            stale_focus_after_touch_recovers_to_page_item_on_first_direction_and_clears_pointer_flag_for_skin(skin);
        }
    }

    fn stale_focus_after_touch_recovers_to_page_item_on_first_direction_and_clears_pointer_flag_for_skin(skin: Option<ActiveSkin>) {
        let ctx = ring_fixture_context(skin);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let bar = Id::unique("top-bar-tab");
        let page = Id::unique("first-page-item");
        let gone = Id::unique("dismissed-touch-target");
        let bar_rect = Rect::from_min_size(egui::pos2(20.0, 10.0), egui::vec2(100.0, 30.0));
        let page_rect = Rect::from_min_size(egui::pos2(20.0, 80.0), egui::vec2(160.0, 50.0));
        let mut focus = Focus { current: Some(gone), by_pointer: true, ..Default::default() };

        // Populate `last` with Bar before Page.
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                focus.item(ui, bar, bar_rect, screen, Place::Bar);
                focus.item(ui, page, page_rect, screen, Place::Page);
            },
        );
        textures.finish(&mut out);

        // Next directional press recovers directly to the first Page item without losing focus.
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.2), ..Default::default() },
            |ui| {
                focus.begin(ui, Some(Dir::Down), false);
                focus.item(ui, bar, bar_rect, screen, Place::Bar);
                focus.item(ui, page, page_rect, screen, Place::Page);
                focus.paint_ring(ui, &Theme::default(), 1.0, 10.0, screen);
            },
        );
        textures.finish(&mut out);
        assert_eq!(focus.current, Some(page));
        assert!(!focus.by_pointer);
        assert!(focus.moved);
        let ring_rects: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(rect.rect),
            _ => None,
        }).collect();
        if skin == Some(ActiveSkin::AuroraDefault) {
            assert_eq!(ring_rects.len(), 6);
            assert_eq!(ring_rects.last().unwrap().center(), page_rect.center());
        } else {
            assert_steam_focus_outline(&out, &focus, page_rect, screen);
        }
    }

    #[test]
    fn stale_focus_snaps_to_nearest_surviving_neighbor_in_same_scene() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 400.0));
        let tab = Id::unique("tab-downloads");
        let row0 = Id::unique("dl-row-0");
        let row1 = Id::unique("dl-row-1");
        let row2 = Id::unique("dl-row-2");
        let tab_rect = Rect::from_min_size(egui::pos2(20.0, 10.0), egui::vec2(100.0, 30.0));
        let r0 = Rect::from_min_size(egui::pos2(20.0, 80.0), egui::vec2(300.0, 50.0));
        let r1 = Rect::from_min_size(egui::pos2(20.0, 150.0), egui::vec2(300.0, 50.0));
        let r2 = Rect::from_min_size(egui::pos2(20.0, 220.0), egui::vec2(300.0, 50.0));
        let mut focus = Focus { current: Some(row1), by_pointer: true, ..Default::default() };

        // Frame 1: user is focused on `row1`.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, tab, tab_rect, screen, Place::Bar);
            focus.item(ui, row0, r0, screen, Place::Page);
            focus.item(ui, row1, r1, screen, Place::Page);
            focus.item(ui, row2, r2, screen, Place::Page);
            assert!(!focus.end(&[row0], tab));
        });
        textures.finish(&mut out);

        // Frame 2: `row1` disappears and `row2` slides into `r1`'s slot.
        // Focus should snap to `row2` rather than jumping back to `row0`.
        let mut assigned = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, tab, tab_rect, screen, Place::Bar);
            focus.item(ui, row0, r0, screen, Place::Page);
            focus.item(ui, row2, r1, screen, Place::Page);
            assigned = focus.end(&[row0], tab);
        });
        textures.finish(&mut out);
        assert!(assigned);
        assert_eq!(focus.current, Some(row2));
        assert!(!focus.by_pointer);

        // Frame 3: `row2` (last row) also finishes; focus snaps to `row0`.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, tab, tab_rect, screen, Place::Bar);
            focus.item(ui, row0, r0, screen, Place::Page);
            assigned = focus.end(&[row0], tab);
        });
        textures.finish(&mut out);
        assert!(assigned);
        assert_eq!(focus.current, Some(row0));
    }

    #[test]
    fn stale_focus_after_pause_frame_preserves_last_and_snaps_to_neighbor() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 400.0));
        let tab = Id::unique("tab-lib");
        let row0 = Id::unique("card-0");
        let row1 = Id::unique("card-1");
        let row2 = Id::unique("card-2");
        let r0 = Rect::from_min_size(egui::pos2(20.0, 80.0), egui::vec2(200.0, 50.0));
        let r1 = Rect::from_min_size(egui::pos2(20.0, 150.0), egui::vec2(200.0, 50.0));
        let r2 = Rect::from_min_size(egui::pos2(20.0, 220.0), egui::vec2(200.0, 50.0));
        let mut focus = Focus { current: Some(row1), ..Default::default() };

        // Frame 1: populate items.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, row0, r0, screen, Place::Page);
            focus.item(ui, row1, r1, screen, Place::Page);
            focus.item(ui, row2, r2, screen, Place::Page);
            focus.end(&[row0], tab);
        });
        textures.finish(&mut out);

        // Frame 2: modal opens and pauses background focus (even without begin()).
        focus.pause_frame();

        // Frame 3: modal closes; `row1` was removed while paused. `last` was preserved so focus snaps to `row2`.
        let mut assigned = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, row0, r0, screen, Place::Page);
            focus.item(ui, row2, r1, screen, Place::Page);
            assigned = focus.end(&[row0], tab);
        });
        textures.finish(&mut out);
        assert!(assigned);
        assert_eq!(focus.current, Some(row2));
    }

    #[test]
    fn stale_focus_falls_back_to_scene_default_when_scene_changes() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 400.0));
        let tab = Id::unique("tab-home");
        let old0 = Id::unique("old-0");
        let old1 = Id::unique("old-1");
        let new0 = Id::unique("new-0");
        let new1 = Id::unique("new-1");
        let r0 = Rect::from_min_size(egui::pos2(20.0, 80.0), egui::vec2(200.0, 50.0));
        let r1 = Rect::from_min_size(egui::pos2(20.0, 150.0), egui::vec2(200.0, 50.0));
        let mut focus = Focus { current: Some(old1), ..Default::default() };

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, old0, r0, screen, Place::Page);
            focus.item(ui, old1, r1, screen, Place::Page);
            focus.end(&[old0], tab);
        });
        textures.finish(&mut out);

        // Completely disjoint page items: scene default `new0` takes precedence.
        let mut assigned = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, new0, r0, screen, Place::Page);
            focus.item(ui, new1, r1, screen, Place::Page);
            assigned = focus.end(&[new0], tab);
        });
        textures.finish(&mut out);
        assert!(assigned);
        assert_eq!(focus.current, Some(new0));
    }

    #[test]
    fn directional_boundary_clamping_holds_focus_and_sets_bump() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let tl = Id::unique("grid-tl");
        let tr = Id::unique("grid-tr");
        let bl = Id::unique("grid-bl");
        let br = Id::unique("grid-br");
        let grid = [
            (tl, Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(100.0, 60.0))),
            (tr, Rect::from_min_size(egui::pos2(160.0, 20.0), egui::vec2(100.0, 60.0))),
            (bl, Rect::from_min_size(egui::pos2(20.0, 120.0), egui::vec2(100.0, 60.0))),
            (br, Rect::from_min_size(egui::pos2(160.0, 120.0), egui::vec2(100.0, 60.0))),
        ];
        let mut focus = Focus { current: Some(tl), ..Default::default() };

        let mut run = |focus: &mut Focus, dir: Option<Dir>| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
                focus.begin(ui, dir, false);
                for (id, rect) in grid {
                    focus.item(ui, id, rect, screen, Place::Page);
                }
            });
            textures.finish(&mut out);
        };

        run(&mut focus, None);
        // Top-left boundary: Up and Left clamp without moving.
        run(&mut focus, Some(Dir::Up));
        assert_eq!(focus.current, Some(tl));
        assert!(!focus.moved);
        assert!(focus.bump.is_some());

        focus.bump = None;
        run(&mut focus, Some(Dir::Left));
        assert_eq!(focus.current, Some(tl));
        assert!(!focus.moved);
        assert!(focus.bump.is_some());

        // Move to top-right, then clamp Right (must not jump to bottom-left).
        run(&mut focus, Some(Dir::Right));
        assert_eq!(focus.current, Some(tr));
        assert!(focus.moved);

        focus.bump = None;
        run(&mut focus, Some(Dir::Right));
        assert_eq!(focus.current, Some(tr));
        assert!(!focus.moved);
        assert!(focus.bump.is_some());

        // Move to bottom-right, then clamp Down.
        run(&mut focus, Some(Dir::Down));
        assert_eq!(focus.current, Some(br));
        assert!(focus.moved);

        focus.bump = None;
        run(&mut focus, Some(Dir::Down));
        assert_eq!(focus.current, Some(br));
        assert!(!focus.moved);
        assert!(focus.bump.is_some());
    }

    #[test]
    fn zero_item_empty_list_is_safe_for_navigation_and_end() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let mut focus = Focus { current: Some(Id::unique("gone")), ..Default::default() };

        let mut assigned = true;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, Some(Dir::Down), true);
            assigned = focus.end(&[Id::unique("missing")], Id::unique("tab"));
            focus.paint_ring(ui, &Theme::default(), 1.0, 10.0, screen);
        });
        textures.finish(&mut out);
        assert!(!assigned);
        assert_eq!(focus.current, None);
        assert!(!focus.moved);
        assert_eq!(focus.focused(), None);
        assert_eq!(focus.current_place(), None);
        assert!(out.shapes.is_empty());

        // Drawer mode with zero items also stays safe and clears stale IDs.
        focus.current = Some(Id::unique("gone-drawer"));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, Some(Dir::Up), false, |_| false, true);
            assigned = focus.end(&[], Id::unique("fallback"));
        });
        textures.finish(&mut out);
        assert!(!assigned);
        assert_eq!(focus.current, None);
        assert!(!focus.moved);
    }

    #[test]
    fn scroller_reveal_and_clamp_keep_tall_and_shrinking_content_visible() {
        let mut sc = Scroller::default();
        // Tall item (> view height) aligns top to viewport so it is never clipped behind the header.
        sc.reveal(100.0, 420.0, 200.0, 20.0);
        assert_eq!(sc.target, 100.0);

        // Item near top never scrolls negative even with large margin.
        sc.target = 50.0;
        sc.reveal(8.0, 48.0, 200.0, 24.0);
        assert_eq!(sc.target, 0.0);

        // Non-finite or zero-height viewport is a safe no-op.
        sc.target = 42.0;
        sc.reveal(10.0, 50.0, 0.0, 12.0);
        sc.reveal(f32::NAN, 50.0, 200.0, 12.0);
        assert_eq!(sc.target, 42.0);

        // Shrinking content clamps both `target` and `pos` immediately into bounds.
        sc.pos = 1200.0;
        sc.target = 1200.0;
        sc.clamp(120.0, 400.0);
        assert_eq!(sc.target, 0.0);
        assert_eq!(sc.pos, 0.0);
    }

    #[test]
    fn end_and_begin_drawer_never_leave_none_when_visible_items_exist() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let skip_tab = Id::unique("drawer-skip-tab");
        let row_a = Id::unique("drawer-row-a");
        let row_b = Id::unique("drawer-row-b");
        let ra = Rect::from_min_size(egui::pos2(20.0, 60.0), egui::vec2(260.0, 48.0));
        let rb = Rect::from_min_size(egui::pos2(20.0, 120.0), egui::vec2(260.0, 48.0));
        let tab_r = Rect::from_min_size(egui::pos2(20.0, 10.0), egui::vec2(100.0, 44.0));

        // 1. Focus::end guarantees non-empty default focus even when `first` & `last` are missing.
        let mut focus = Focus::default();
        let mut assigned = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, skip_tab, tab_r, screen, Place::Bar);
            focus.item(ui, row_a, ra, screen, Place::Page);
            focus.item(ui, row_b, rb, screen, Place::Page);
            assigned = focus.end(&[Id::unique("nonexistent")], Id::unique("also-missing"));
        });
        textures.finish(&mut out);
        assert!(assigned);
        assert_eq!(focus.current, Some(row_a));

        // 2. begin_drawer with `current == None` and `dir == None` immediately recovers
        //    to the first non-skipped drawer item without leaving a focusless frame.
        focus.current = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |id| id == skip_tab, false);
            assert_eq!(focus.current, Some(row_a));
            focus.item(ui, skip_tab, tab_r, screen, Place::Bar);
            focus.item(ui, row_a, ra, screen, Place::Page);
            focus.item(ui, row_b, rb, screen, Place::Page);
        });
        textures.finish(&mut out);
        assert_eq!(focus.current, Some(row_a));
        assert!(!focus.by_pointer);
    }

    #[test]
    fn reduced_motion_snaps_since_and_ring_without_idle_repaint_tails() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let a = Id::unique("rm-a");
        let b = Id::unique("rm-b");
        let ra = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(120.0, 48.0));
        let rb = Rect::from_min_size(egui::pos2(20.0, 120.0), egui::vec2(120.0, 48.0));
        let mut focus = Focus { current: Some(a), ..Default::default() };

        // Warm up egui context (first two frames always schedule settling repaints)
        // and establish item layout before asserting zero idle repaint tails.
        for step in 0..3 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + step as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    focus.item(ui, a, ra, screen, Place::Page);
                    focus.item(ui, b, rb, screen, Place::Page);
                    focus.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
                },
            );
            textures.finish(&mut out);
        }

        // Move focus under reduced motion -> snaps immediately with zero idle repaint tail.
        let mut since_val = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.4), ..Default::default() }, |ui| {
            focus.begin(ui, Some(Dir::Down), false);
            focus.item(ui, a, ra, screen, Place::Page);
            focus.item(ui, b, rb, screen, Place::Page);
            since_val = since(ui, 1.4, 0.3);
            focus.paint_ring(ui, &Theme::default(), 1.0, 8.0, screen);
        });
        textures.finish(&mut out);
        assert_eq!(focus.current, Some(b));
        assert_eq!(since_val, 1.0);
        assert!(!focus.ring_spring.is_animating());
        assert_eq!(focus.ring_spring.rect(), Some(rb));
        assert!(
            out.viewport_output
                .values()
                .all(|v| v.repaint_delay > std::time::Duration::ZERO),
            "reduced motion must not schedule immediate idle repaint tails"
        );
    }

    #[test]
    fn m29d_focus_ring_actual_wakes_stop_when_entirely_clipped() {
        use std::time::Duration;
        let ctx = ring_fixture_context(Some(ActiveSkin::SteamGameMode));
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 450.0));
        let cover_clip = Rect::from_min_max(screen.min, egui::pos2(75.0, screen.max.y));
        let a = Id::unique("m29d-focus-a");
        let b = Id::unique("m29d-focus-b");
        let ra = Rect::from_min_size(egui::pos2(300.0, 80.0), egui::vec2(130.0, 45.0));
        let rb = ra.translate(egui::vec2(0.0, 100.0));
        let mut focus = Focus { current: Some(a), ..Default::default() };
        let mut frame = |tick: u64, clip, next, pointer_moved| {
            let mut previous_ring_wake = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + tick as f64 / 120.0),
                    predicted_dt: 1.0 / 120.0,
                    // This point is outside both rows. egui still requests its own
                    // viewport repaint for the raw event, independently of the ring.
                    events: if pointer_moved {
                        vec![egui::Event::PointerMoved(egui::pos2(10.0, 10.0))]
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                },
                |ui| {
                    // egui exposes the preceding pass's real request call sites.
                    // Focus::item and paint_ring are the only requesters in this file.
                    previous_ring_wake = ui.ctx().repaint_causes().iter()
                        .any(|cause| cause.file == file!());
                    focus.begin(ui, next, false);
                    // Both item registration and ring painting observe the actual page clip.
                    focus.item(ui, a, ra, clip, Place::Page);
                    focus.item(ui, b, rb, clip, Place::Page);
                    focus.paint_ring(ui, &Theme::default(), 1.42, 4.0, clip);
                },
            );
            textures.finish(&mut out);
            assert_eq!(out.platform_output.num_completed_passes, 1,
                "fixture must read the previous frame's causes, not a sizing pass");
            let animated_ink = out.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Rect(rect)
                    if rect.stroke.width > 2.0
                    && rect.rect.expand(rect.stroke.width).intersects(clipped.clip_rect))
            });
            (
                out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                previous_ring_wake,
                focus.current,
                focus.steam_ring_anim.is_animating(),
                animated_ink,
            )
        };

        for tick in 0..4 {
            frame(tick, cover_clip, None, false);
        }
        let (delay, _, current, animating, ink) = frame(4, cover_clip, Some(Dir::Down), true);
        assert_eq!(current, Some(b), "clipping must not prevent the logical focus move");
        assert!(animating && !ink, "the clipped motion must be live but invisible");
        assert_eq!(delay, Duration::ZERO, "the unrelated pointer event wakes the viewport");
        for tick in 5..124 {
            let (delay, previous_ring_wake, _, _, ink) = frame(tick, cover_clip, None, false);
            assert!(!previous_ring_wake && !ink,
                "off-clip focus must not request a repaint at tick {}", tick - 1);
            if tick >= 6 {
                assert!(delay > Duration::from_millis(40),
                    "off-clip viewport must settle after egui's one outstanding pass (tick {tick})");
            }
        }

        let (delay, previous_ring_wake, current, animating, ink) =
            frame(124, screen, Some(Dir::Up), false);
        assert!(!previous_ring_wake);
        assert_eq!(current, Some(a));
        assert!(animating && ink);
        assert_eq!(delay, Duration::ZERO,
            "visible focus still requests an immediate animation sample");

        let (delay, previous_ring_wake, _, animating, ink) = frame(125, cover_clip, None, false);
        assert!(previous_ring_wake, "attribute the visible wake to the real ring painter");
        assert!(animating && !ink);
        assert_eq!(delay, Duration::ZERO, "egui carries the visible wake for one pass");
        let (_, previous_ring_wake, _, animating, ink) = frame(126, cover_clip, None, false);
        assert!(!previous_ring_wake && animating && !ink,
            "covering a running pulse must not enqueue another focus wake");
        // Removing off-clip interactive rows triggers one egui widget-change pass on tick 125;
        // once egui drains that single pass, the covered viewport stays idle without focus wakes.
        let (delay, previous_ring_wake, _, animating, ink) = frame(127, cover_clip, None, false);
        assert!(!previous_ring_wake && animating && !ink,
            "covered focus must remain silent while hidden");
        assert!(delay > Duration::from_millis(40));

        for tick in 128..462 {
            let (delay, previous_ring_wake, _, _, _) = frame(tick, screen, None, false);
            if tick == 128 {
                assert!(!previous_ring_wake);
                assert_eq!(delay, Duration::ZERO, "uncovering resumes the live entrance");
            }
            if tick == 201 {
                assert!(previous_ring_wake && delay > Duration::ZERO
                    && delay <= Duration::from_millis(33),
                    "visible pulse still requests delayed samples");
            }
        }
        let (delay, previous_ring_wake, _, animating, _) = frame(462, screen, None, false);
        assert!(!previous_ring_wake && !animating);
        assert!(delay > Duration::from_millis(40));

        // Moving focus while visible starts both item glow and ring animation;
        // covering on the next frame must silence both immediately.
        let (delay, previous_ring_wake, current, animating, ink) =
            frame(463, screen, Some(Dir::Down), false);
        assert!(!previous_ring_wake && current == Some(b) && animating && ink);
        assert_eq!(delay, Duration::ZERO);
        let (delay, previous_ring_wake, _, animating, ink) = frame(464, cover_clip, None, false);
        assert!(previous_ring_wake && animating && !ink && delay == Duration::ZERO);
        let (_, previous_ring_wake, _, animating, ink) = frame(465, cover_clip, None, false);
        assert!(!previous_ring_wake && animating && !ink,
            "covering an active focus-glow transition must not request another repaint");
        let (delay, previous_ring_wake, _, animating, ink) = frame(466, cover_clip, None, false);
        assert!(!previous_ring_wake && animating && !ink && delay > Duration::from_millis(40));
    }

    #[test]
    fn steam_focus_ring_anim_triggers_on_target_change_and_respects_reduced_motion() {
        let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let a = Id::unique("steam-ring-a");
        let b = Id::unique("steam-ring-b");
        let ra = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(120.0, 48.0));
        let rb = Rect::from_min_size(egui::pos2(20.0, 120.0), egui::vec2(120.0, 48.0));

        // 1. SteamGameMode + normal motion: triggers 4-stage animation on focus target change.
        let ctx_anim = egui::Context::default();
        let mut textures_anim = FrameTextures::default();
        ctx_anim.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                super::super::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        super::super::paint::set_reduced_motion_ctx(&ctx_anim, false);
        let mut focus_anim = Focus { current: Some(a), ..Default::default() };
        let mut out = ctx_anim.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
            focus_anim.begin(ui, None, false);
            focus_anim.item(ui, a, ra, screen, Place::Page);
            focus_anim.item(ui, b, rb, screen, Place::Page);
            focus_anim.paint_ring(ui, &Theme::default(), 1.0, 4.0, screen);
        });
        textures_anim.finish(&mut out);
        let mut out = ctx_anim.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.016), ..Default::default() }, |ui| {
            focus_anim.begin(ui, Some(Dir::Down), false);
            focus_anim.item(ui, a, ra, screen, Place::Page);
            focus_anim.item(ui, b, rb, screen, Place::Page);
            focus_anim.paint_ring(ui, &Theme::default(), 1.0, 4.0, screen);
        });
        textures_anim.finish(&mut out);
        assert_eq!(focus_anim.current, Some(b));
        assert!(focus_anim.steam_ring_anim.is_animating(), "focus change must start 4-stage SteamFocusRingAnim");
        let sample = focus_anim.steam_ring_anim.sample();
        assert!(sample.outline_width_px > 2.0, "collapsing outline should start wider than steady 2px");
        assert!(sample.flash_alpha > 0.0, "initial focus change must emit white flash wash");

        // 2. SteamGameMode + reduced_motion: snaps immediately with zero idle repaint tail.
        let ctx_rm = egui::Context::default();
        let mut textures_rm = FrameTextures::default();
        ctx_rm.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                super::super::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        super::super::paint::set_reduced_motion_ctx(&ctx_rm, true);
        let mut focus_rm = Focus { current: Some(a), ..Default::default() };
        for step in 0..3 {
            let mut out = ctx_rm.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + step as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus_rm.begin(ui, None, false);
                    focus_rm.item(ui, a, ra, screen, Place::Page);
                    focus_rm.item(ui, b, rb, screen, Place::Page);
                    focus_rm.paint_ring(ui, &Theme::default(), 1.0, 4.0, screen);
                },
            );
            textures_rm.finish(&mut out);
        }
        let mut out = ctx_rm.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.4), ..Default::default() }, |ui| {
            focus_rm.begin(ui, Some(Dir::Down), false);
            focus_rm.item(ui, a, ra, screen, Place::Page);
            focus_rm.item(ui, b, rb, screen, Place::Page);
            focus_rm.paint_ring(ui, &Theme::default(), 1.0, 4.0, screen);
        });
        textures_rm.finish(&mut out);
        assert_eq!(focus_rm.current, Some(b));
        assert!(!focus_rm.steam_ring_anim.is_animating(), "reduced_motion must never animate SteamFocusRingAnim");
        let rm_sample = focus_rm.steam_ring_anim.sample();
        assert!((rm_sample.outline_width_px - 2.0).abs() < 1e-4);
        assert!((rm_sample.outline_alpha - 0.6).abs() < 1e-4);
        assert_eq!(rm_sample.flash_alpha, 0.0);
        assert!(
            out.viewport_output
                .values()
                .all(|v| v.repaint_delay > std::time::Duration::ZERO),
            "SteamGameMode reduced_motion must schedule zero idle repaints"
        );
    }
}

#[cfg(test)]
#[test]
fn drawer_up_reaches_scrolled_rows_before_fixed_controls() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let tab = Id::unique("tab");
    let other_tab = Id::unique("other-tab");
    let banner = Id::unique("banner");
    let rows = [Id::unique("first"), Id::unique("second")];
    let mut focus = Focus { current: Some(rows[1]), ..Default::default() };
    let mut frame = |dir, expected| {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            focus.begin_drawer(ui, dir, false, |id| id == other_tab, false);
            assert_eq!(focus.current, Some(expected));
            for (id, x, y, place) in [
                (tab, 0.0, 15.0, Place::Bar),
                (other_tab, 50.0, 15.0, Place::Bar),
                (banner, 0.0, 50.0, Place::Bar),
                (rows[0], 0.0, 36.0, Place::Page),
                (rows[1], 0.0, 99.0, Place::Page),
            ] {
                let rect = Rect::from_min_size(egui::pos2(x, y), egui::vec2(40.0, 20.0));
                focus.item(ui, id, rect, ui.clip_rect(), place);
            }
        });
        textures.finish(&mut output);
    };
    frame(None, rows[1]);
    frame(Some(Dir::Up), rows[0]);
    frame(Some(Dir::Up), banner);
    frame(Some(Dir::Up), tab);
    frame(Some(Dir::Down), banner);
    frame(Some(Dir::Down), rows[0]);
}

#[cfg(test)]
#[test]
fn cross_zone_nearest_y_fallback_reaches_short_pane_from_lower_rail_tab() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(420.0, 600.0));
    let content_top = Id::unique("qam-content-top");
    let content_mid = Id::unique("qam-content-mid");
    let rail_bottom = Id::unique("qam-rail-bottom");
    let mut focus = Focus { current: Some(rail_bottom), ..Default::default() };

    let mut run = |dir: Option<Dir>| {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
            focus.begin(ui, dir, false);
            focus.item(ui, content_top, Rect::from_min_size(egui::pos2(16.0, 60.0), egui::vec2(300.0, 48.0)), screen, Place::Page);
            focus.item(ui, content_mid, Rect::from_min_size(egui::pos2(16.0, 120.0), egui::vec2(300.0, 48.0)), screen, Place::Page);
            focus.item(ui, rail_bottom, Rect::from_min_size(egui::pos2(356.0, 460.0), egui::vec2(48.0, 48.0)), screen, Place::Bar);
        });
        textures.finish(&mut out);
    };

    run(None);
    run(Some(Dir::Left));
    assert_eq!(focus.current, Some(content_mid), "lower rail tab must fall back to nearest-Y content row");
    assert!(focus.moved);
    focus.step(Dir::Right, 1.1);
    assert_eq!(focus.current, Some(rail_bottom), "a page row can still return to a non-header rail");
}

#[cfg(test)]
#[test]
fn compact_multi_row_chip_strip_wraps_horizontally_in_reading_order() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 200.0));
    let c1 = Id::unique("chip-1");
    let c2 = Id::unique("chip-2");
    let c3 = Id::unique("chip-3");
    let c4 = Id::unique("chip-4");
    let chips = [
        (c1, Rect::from_min_size(egui::pos2(16.0, 20.0), egui::vec2(100.0, 36.0))),
        (c2, Rect::from_min_size(egui::pos2(128.0, 20.0), egui::vec2(100.0, 36.0))),
        (c3, Rect::from_min_size(egui::pos2(16.0, 66.0), egui::vec2(100.0, 36.0))),
        (c4, Rect::from_min_size(egui::pos2(128.0, 66.0), egui::vec2(100.0, 36.0))),
    ];
    let mut focus = Focus { current: Some(c2), ..Default::default() };

    let mut run = |dir: Option<Dir>| -> Option<Id> {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ui| {
            focus.begin(ui, dir, false);
            for (id, rect) in chips {
                focus.item(ui, id, rect, screen, Place::Page);
            }
        });
        textures.finish(&mut out);
        focus.current
    };

    run(None);
    assert_eq!(run(Some(Dir::Right)), Some(c3), "Right at end of chip row 1 should wrap to start of row 2");
    assert_eq!(run(Some(Dir::Left)), Some(c2), "Left at start of chip row 2 should wrap back to end of row 1");
}

#[cfg(test)]
#[test]
fn steppable_tracking_swaps_per_frame_and_survives_pause_frame() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let slider = Id::unique("qam-slider");
    let button = Id::unique("qam-button");
    let mut focus = Focus::default();

    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        focus.begin(ui, None, false);
        focus.mark_steppable(slider);
    });
    textures.finish(&mut out);
    assert!(focus.was_steppable(slider));
    assert!(!focus.was_steppable(button));

    focus.pause_frame();
    assert!(focus.was_steppable(slider), "pause_frame must preserve steppable IDs");
    assert!(!focus.was_steppable(button));
}

#[cfg(test)]
mod overlay_press_tests {
    use super::*;
    #[test]
    fn overlay_consumes_a_once_without_changing_focus() {
        let origin = Id::unique("wifi-fixture-origin");
        let mut focus = Focus { press: true, current: Some(origin), ..Focus::default() };
        assert!(focus.take_press());
        assert!(!focus.take_press());
        assert_eq!(focus.current, Some(origin));
    }

    #[test]
    fn m49x_retired_opener_cannot_confirm_the_nearest_live_neighbor() {
        let old = Id::new("retired modal opener");
        let neighbor = Id::new("nearest live row");
        let default = Id::new("first default row");
        let bar = Id::new("near bar");
        let rect = |y| Rect::from_min_size(egui::pos2(20.0, y), egui::vec2(90.0, 40.0));
        let item = |id, y, place| Item { id, rect: rect(y), place, pointer_rect: None };
        // Same scene, opener retired under a nested cover. Covered paint
        // cannot reconcile the old selection. On the first active pass, the
        // neighbour is closer than the default and must never inherit A.
        let mut focus = Focus {
            current: Some(old),
            by_pointer: true,
            paused: true,
            restoring: true,
            press: true,
            restore_reveal: Some(old),
            ring_target: Some((old, rect(100.0), 1.0, None)),
            last: vec![item(default, 20.0, Place::Page), item(old, 100.0, Place::Page),
                item(neighbor, 180.0, Place::Page)],
            items: vec![item(default, 20.0, Place::Page), item(neighbor, 101.0, Place::Page),
                item(bar, 100.0, Place::Bar)],
            ..Default::default()
        };
        assert!(!focus.end(&[default], bar));
        assert_eq!(focus.current, Some(old));
        assert_eq!(focus.restore_reveal, Some(old));
        focus.paused = false;
        assert!(focus.end(&[default], bar));
        assert_eq!(focus.current, Some(neighbor));
        assert_eq!(focus.restore_reveal, Some(neighbor));
        assert!(!focus.press, "retired opener edge cannot transfer to neighbour");
        assert!(!focus.by_pointer);
        assert!(focus.ring_target.is_none());
    }
}

#[cfg(test)]
mod drawer_drag_contract {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, pos2, vec2};
    fn left(pos: egui::Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }
    #[test]
    fn w12_vertical_drag_never_clicks_on_return_even_same_frame() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 300.0));
        let p = pos2(20.0, 100.0);
        let mut drag = DrawerPointerDrag::default();
        assert!(!drag.update(&[left(p, true)], bounds, true).blocked);
        let a = drag.update(&[Event::PointerMoved(pos2(20.0, 75.0))], bounds, true);
        assert!(a.blocked);
        assert_eq!(a.scroll, 25.0);
        let b = drag.update(&[Event::PointerMoved(p), left(p, false), Event::PointerGone], bounds, true);
        assert!(b.blocked);
        assert_eq!(b.scroll, -25.0);
        assert!(!drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
        assert!(drag.update(&[left(p, true), Event::PointerMoved(pos2(20.0, 70.0)),
            Event::PointerMoved(p), left(p, false)], bounds, true).blocked);
    }
    #[test]
    fn w47_drawer_touch_cancel_drains_projected_release_in_every_order() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 300.0));
        let p = pos2(36.0, 88.0);
        let cancel = || Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(1),
            phase: egui::TouchPhase::Cancel, pos: p, force: None,
        };
        for cancellation in [vec![cancel(), left(p, false)], vec![left(p, false), cancel()], vec![cancel()]] {
            let mut drag = DrawerPointerDrag::default();
            assert!(!drag.update(&[left(p, true)], bounds, true).blocked);
            let stopped = drag.update(&cancellation, bounds, true);
            assert!(stopped.blocked);
            assert_eq!(stopped.scroll, 0.0);
            assert!(drag.contact.is_none());
            if cancellation.len() == 1 {
                assert!(drag.update(&[], bounds, true).blocked);
                assert!(drag.update(&[left(p, false)], bounds, true).blocked);
            }
            assert!(!drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
        }
        // A cancelled batch cannot scroll even if projected motion precedes it.
        let mut drag = DrawerPointerDrag::default();
        drag.update(&[left(p, true)], bounds, true);
        let stopped = drag.update(&[Event::PointerMoved(p + egui::vec2(0.0, 30.0)), cancel()], bounds, true);
        assert!(stopped.blocked && stopped.cancelled_only);
        assert_eq!(stopped.scroll, 0.0);
        // If the cancelled contact never projects an up, a separately
        // delivered down is still allowed to start a different gesture.
        assert!(!drag.update(&[left(p, true)], bounds, true).blocked);
        assert!(!drag.update(&[left(p, false)], bounds, true).blocked);
        // A mixed batch ending in a new down is retired in full. Its late
        // release is still not a valid click, but the following tap is.
        drag.update(&[left(p, true)], bounds, true);
        assert!(drag.update(&[left(p, false), cancel(), left(p, true)], bounds, true).blocked);
        assert!(drag.update(&[left(p, false)], bounds, true).blocked);
        assert!(!drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
    }

    #[test]
    fn w52_drawer_loss_retires_whole_batch_and_old_release_on_reopen() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 300.0));
        let p = pos2(20.0, 100.0);
        let moved = p + vec2(0.0, 40.0);
        for events in [
            vec![Event::PointerMoved(moved), left(moved, false), Event::WindowFocused(false)],
            vec![Event::PointerMoved(moved), Event::PointerGone, left(moved, false)],
        ] {
            let mut drag = DrawerPointerDrag::default();
            assert!(drag.update(&[left(p, true)], bounds, true).started);
            let retired = drag.update(&events, bounds, true);
            assert!(retired.blocked && retired.scroll == 0.0);
            assert!(!drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
        }
        let mut genuine = DrawerPointerDrag::default();
        genuine.update(&[left(p, true)], bounds, true);
        let end = Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
            phase: egui::TouchPhase::End, pos: p, force: None };
        assert!(!genuine.update(&[end, Event::PointerGone, left(p, false)], bounds, true).blocked);
        let mut scroll = Scroller::default();
        assert!(scroll.drawer_drag.update(&[left(p, true)], bounds, true).started);
        assert!(scroll.cancel_drawer_gesture());
        assert!(scroll.drawer_drag.update(&[], bounds, true).blocked);
        assert!(scroll.drawer_drag.update(&[left(p, false)], bounds, true).blocked);
        assert!(!scroll.drawer_drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
        // The owner may be covered before its down is delivered. It cannot
        // donate that release to a reactivated pane.
        let mut inactive = DrawerPointerDrag::default();
        assert!(inactive.update(&[left(p, true)], bounds, false).blocked);
        assert!(inactive.update(&[], bounds, false).blocked);
        assert!(inactive.update(&[left(p, false)], bounds, true).blocked);
        assert!(!inactive.update(&[left(p, true), left(p, false)], bounds, true).blocked);
        // Changed pane bounds retire the entire in-flight batch as well.
        let mut changed = DrawerPointerDrag::default();
        changed.update(&[left(p, true)], bounds, true);
        let new_bounds = bounds.translate(vec2(4.0, 0.0));
        assert!(changed.update(&[left(p, true)], new_bounds, true).blocked);
        assert!(changed.update(&[left(p, false)], new_bounds, true).blocked);
        assert!(!changed.update(&[left(p, true), left(p, false)], new_bounds, true).blocked);
    }

    #[test]
    fn w52_drawer_multifinger_and_missing_up_retire_before_fresh_tap() {
        use egui::TouchPhase;
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 300.0));
        let p = pos2(30.0, 70.0);
        let touch = |id, phase| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos: p, force: None,
        };
        for ambiguous in [
            vec![touch(2, TouchPhase::Start), Event::PointerMoved(p + vec2(0.0, 40.0))],
            vec![touch(1, TouchPhase::End), Event::PointerGone],
        ] {
            let mut drag = DrawerPointerDrag::default();
            assert!(drag.update(&[touch(1, TouchPhase::Start), left(p, true)], bounds, true).started);
            let retired = drag.update(&ambiguous, bounds, true);
            assert!(retired.blocked && retired.scroll == 0.0);
            assert!(drag.update(&[left(p, false)], bounds, true).blocked);
            let fresh = drag.update(&[touch(3, TouchPhase::Start), left(p, true), left(p, false)], bounds, true);
            assert!(fresh.started && fresh.ended && !fresh.blocked);
        }
    }

    #[test]
    fn w52_owned_release_then_momentum_is_retired_but_pre_down_inertia_is_not_the_tap() {
        use egui::{TouchPhase,MouseWheelSource};
        let bounds=Rect::from_min_size(pos2(0.0,0.0),vec2(220.0,300.0));
        let p=pos2(40.0,80.0);
        let momentum=Event::MouseWheel{unit:egui::MouseWheelUnit::Point,
            delta:vec2(0.0,0.4),phase:TouchPhase::Move,
            source:MouseWheelSource::Momentum,modifiers:Modifiers::NONE};
        let mut drag=DrawerPointerDrag::default();
        assert!(!drag.update(&[momentum.clone(),left(p,true)],bounds,true).blocked);
        let release=drag.update(&[left(p,false),momentum.clone()],bounds,true);
        assert!(release.blocked && release.ended && release.hold_visible && release.cancelled_only);
        assert_eq!(release.scroll,0.0);
        let fresh=drag.update(&[momentum.clone(),left(p,true),left(p,false)],bounds,true);
        assert!(fresh.started && fresh.ended && fresh.hold_visible && !fresh.blocked);
        let mut separate=DrawerPointerDrag::default();
        assert!(separate.update(&[left(p,true),left(p,false),momentum],bounds,true).blocked);
    }

    #[test]
    fn w12_drawer_drag_scope_focus_loss_and_horizontal_do_not_scroll() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 300.0));
        let p = pos2(20.0, 100.0);
        let outside = pos2(230.0, 100.0);
        let mut drag = DrawerPointerDrag::default();
        let a = drag.update(&[left(outside, true), Event::PointerMoved(p), left(p, false)], bounds, true);
        assert!(!a.blocked);
        assert_eq!(a.scroll, 0.0);
        drag.update(&[left(p, true)], bounds, true);
        assert!(drag.update(&[], bounds, false).blocked);
        let b = drag.update(&[left(p, false)], bounds, true);
        assert!(b.blocked);
        assert_eq!(b.scroll, 0.0);
        let c = drag.update(&[left(p, true), Event::PointerMoved(pos2(55.0, 101.0)), left(p, false)], bounds, true);
        assert!(c.blocked);
        assert_eq!(c.scroll, 0.0);
        assert!(!drag.update(&[left(p, true), left(p, false)], bounds, true).blocked);
    }
}
