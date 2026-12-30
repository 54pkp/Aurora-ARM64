//! Gap10: an R5 press submenu, not a keyboard picker or an input injector.
use super::{GameControllerConfig, GameControllerConfigStore, R5Button, R5Press, R5Program};
use super::{gap9::FrameChoice, r5_effective, r5_press_label, save_r5_to};
use crate::bigpicture::{
    focus::{Focus, Place},
    paint,
};
use i18n::t;
use egui::{Align2, Color32, Id, Rect, Sense, Ui, pos2, vec2};
use model::AppId;
use ui::{icons, widgets as w};

pub(super) const MODES: [R5Press; 6] = [
    R5Press::Regular,
    R5Press::Double,
    R5Press::Long,
    R5Press::Start,
    R5Press::Release,
    R5Press::ChordLb,
];

/// Do not reinterpret a legacy shell action (e.g. Screenshot) as an unbound
/// virtual gamepad command just to present a reference sheet.
pub(super) fn supported(cfg: &GameControllerConfig) -> bool {
    match cfg.r5_program {
        Some(p) => p.bounded() == p,
        None => {
            cfg.back_paddles.r5.trim().eq_ignore_ascii_case("Unbound")
                || R5Button::from_legacy(&cfg.back_paddles.r5) != R5Button::Unbound
        }
    }
}

/// Inspect under the store lock. Only this game's reviewed R5 may change. Even
/// confirming Regular must not materialize a program over a legacy binding.
pub(super) fn confirm(
    store: &mut GameControllerConfigStore,
    game: AppId,
    shown: &GameControllerConfig,
    press: R5Press,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    if game == 0 {
        return false;
    }
    let current = store.get(game);
    if !supported(&current)
        || current.r5_program != shown.r5_program
        || (current.r5_program.is_none() && current.back_paddles.r5 != shown.back_paddles.r5)
    {
        return false;
    }
    let mut p = r5_effective(&current);
    if p.press == press {
        return true;
    }
    p.press = press;
    save_r5_to(store, game, Some(p), write)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Sheet {
    parent: Rect,
    choices: Rect,
    row: f32,
    unit: f32,
}

impl Sheet {
    /// Adjacent menus, the dependent column lower than its parent. Fit the
    /// entire hit area, not just its paint, or defer to the original compact UI.
    pub(super) fn fit(screen: Rect, visible: Rect, unit: f32) -> Option<Self> {
        if !screen.is_finite() || !visible.is_finite() || !unit.is_finite() || unit <= 0.0 {
            return None;
        }
        let row = 91.0 * unit;
        let width = 532.0 * unit;
        let total_w = 2.0 * width;
        let total_h = 8.0 * row + 8.0 * unit;
        let avail = screen.intersect(visible);
        if !avail.is_finite()
            || !avail.is_positive()
            || avail.width() + 0.01 < total_w
            || avail.height() + 0.01 < total_h
        {
            return None;
        }
        let center = screen.center() + vec2(0.0, 6.0 * unit);
        let left = (center.x - width).clamp(avail.left(), (avail.right() - total_w).max(avail.left()));
        let top = (center.y - (4.0 * row + 4.0 * unit))
            .clamp(avail.top(), (avail.bottom() - total_h).max(avail.top()));
        let parent = Rect::from_min_size(pos2(left, top), vec2(width, total_h));
        let choices = Rect::from_min_size(
            pos2(parent.right(), parent.top() + 132.0 * unit),
            vec2(width, row * MODES.len() as f32),
        );
        let bounds = parent.union(choices);
        (screen.contains_rect(bounds) && visible.contains_rect(bounds)).then_some(Self {
            parent,
            choices,
            row,
            unit,
        })
    }

    fn choice(self, i: usize) -> Rect {
        Rect::from_min_size(
            self.choices.min + vec2(0.0, self.row * i as f32),
            vec2(self.choices.width(), self.row),
        )
    }

    fn back(self) -> Rect {
        Rect::from_min_max(
            pos2(self.parent.left(), self.parent.bottom() - self.row),
            self.parent.max,
        )
    }
}

/// A refit (or return after a different surface drew) retires the press
/// column's old touch owner before accepting a fresh gesture.
#[derive(Default)]
pub(super) struct SheetInput {
    last: Option<(u64, Sheet)>,
    generation: u64,
    blocked: Option<u64>,
}

impl SheetInput {
    pub(super) fn observe(&mut self, frame: u64, sheet: Sheet) -> (u64, bool) {
        let continuous = self.last.replace((frame, sheet)).is_some_and(|(last, previous)| {
            (last == frame || last.checked_add(1) == Some(frame)) && previous == sheet
        });
        if !continuous {
            self.generation = self.generation.wrapping_add(1);
            self.blocked = Some(frame);
        }
        (self.generation, self.blocked != Some(frame))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Intent {
    Back,
    Pick(R5Press),
}

// Egui's nearest-click hit slop can assign a contact a pixel inside a
// noninteractive panel to a neighbouring backdrop strip. A dismissal must
// also own an exact outside press in this same continuously visible sheet.
#[derive(Clone, Copy, Default)]
struct BackdropGesture {
    frame: Option<u64>,
    geometry: Option<[Rect; 3]>,
    origin: Option<usize>,
}

impl BackdropGesture {
    fn observe(
        &mut self, frame: u64, geometry: [Rect; 3], strips: &[Rect; 6],
        active: bool, events: &[egui::Event], primary_down: bool,
    ) -> Option<usize> {
        if !active {
            self.origin = None;
            self.frame = Some(frame);
            self.geometry = Some(geometry);
            return None;
        }
        if self.frame == Some(frame) { return None; }
        let continuous = self.frame.and_then(|f| f.checked_add(1)) == Some(frame)
            && self.geometry == Some(geometry);
        self.frame = Some(frame);
        self.geometry = Some(geometry);
        if !continuous {
            // A new/refitted/reopened sheet must present its fresh bounds
            // before a contact can own any backdrop strip.
            self.origin = None;
            return None;
        }
        let [parent, choices, _] = geometry;
        let strip_at = |pos: egui::Pos2| {
            if parent.contains(pos) || choices.contains(pos) { return None; }
            strips.iter().position(|r| r.is_positive() && r.contains(pos))
        };
        let mut release = None;
        let mut release_count = 0;
        for event in events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    if *pressed {
                        self.origin = strip_at(*pos);
                    } else {
                        release_count += 1;
                        release = self.origin.take().filter(|i| strip_at(*pos) == Some(*i));
                    }
                }
                egui::Event::PointerMoved(pos) if self.origin.is_some() && strip_at(*pos) != self.origin => {
                    self.origin = None;
                }
                egui::Event::PointerGone => {
                    // Native touch-up sends release, then PointerGone to
                    // clear hover. Only retire a still-held origin here; a
                    // loss before release cannot authorize a later click.
                    self.origin = None;
                }
                egui::Event::WindowFocused(false)
                | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => {
                    self.origin = None;
                    release = None;
                }
                _ => {}
            }
        }
        if !primary_down { self.origin = None; }
        if release_count == 1 { release } else { None }
    }
}

fn choice_caption(p:&egui::Painter,bounds:Rect,value:&str,size:f32)->std::sync::Arc<egui::Galley> {
    // Preserve the normal font where it fits, then measure the exact full
    // caption at one smaller size before eliding at the geometric boundary.
    let layout=|size:f32,max_rows:usize| {
        let mut job=egui::text::LayoutJob::simple(value.to_owned(),w::font_medium(size),
            Color32::PLACEHOLDER,bounds.width().max(1.0));
        job.wrap.break_anywhere=true;job.wrap.max_rows=max_rows;
        p.layout_job(job)
    };
    let first=layout(size,2);
    if !first.elided && first.size().y<=bounds.height(){return first;}
    let compact=layout(size*0.82,2);
    if compact.size().y<=bounds.height(){compact}else{layout(size*0.82,1)}
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    sheet: Sheet,
    viewport: Rect,
    base: Id,
    p: R5Program,
    first: bool,
    ready: bool,
    failed: bool,
) -> Option<Intent> {
    let Sheet {
        parent,
        choices,
        row,
        unit: u,
    } = sheet;
    let clip = viewport.intersect(ui.clip_rect());
    let active = ui.is_enabled() && ui.is_visible()
        && clip.is_finite() && clip.contains_rect(parent.union(choices))
        && crate::bigpicture::handoff::focused(ui.ctx());
    let mut passive_focus = Focus::default();
    let focus = if active { focus } else { &mut passive_focus };
    if !ready {
        let _ = focus.take_press();
        focus.suppress_drawer_pointer();
    }
    let canvas = ui.painter().with_clip_rect(clip);
    let fill = Color32::from_rgb(35, 38, 46);
    let ink = Color32::from_rgb(223, 226, 230);
    let muted = Color32::from_rgb(172, 180, 190);
    let dark = Color32::from_rgb(16, 22, 30);
    canvas.rect_filled(clip, 0, Color32::from_black_alpha(215));
    canvas.rect_filled(parent, 0, fill);
    canvas.rect_filled(choices, 0, fill);
    let text = |r: Rect, y: f32, value: &str, size: f32, color: Color32| {
        paint::line(
            &canvas.with_clip_rect(clip.intersect(r)),
            pos2(r.left() + 29.0 * u, y),
            Align2::LEFT_CENTER,
            value,
            w::font_medium(size * u),
            color,
            (r.width() - 92.0 * u).max(1.0),
        );
    };
    // Choice and Back captions have their own actual decision rectangle.
    // Two-line fit must not intrude into the selected check/icon lane.
    let choice_text = |r: Rect, value: &str, size: f32, color: Color32| {
        let bounds=Rect::from_min_max(pos2(r.left()+29.0*u,r.top()+8.0*u),
            pos2(r.right()-63.0*u,r.bottom()-8.0*u));
        let galley=choice_caption(&canvas,bounds,value,size*u);
        canvas.with_clip_rect(clip.intersect(bounds)).galley(
            pos2(bounds.left(),bounds.center().y-galley.size().y*0.5),galley,color);
    };
    // The left side is the currently edited branch and live local context,
    // not fabricated Steam commands. Only Back and the six real modes are targets.
    let header = Rect::from_min_size(parent.min, vec2(parent.width(), row));
    canvas.rect_filled(header, 0, Color32::from_rgb(213, 218, 224));
    choice_text(header, r5_press_label(p.press), 29.0, dark);
    canvas.text(
        pos2(header.right() - 28.0 * u, header.center().y),
        Align2::RIGHT_CENTER,
        icons::CARET_RIGHT,
        w::font(24.0 * u),
        dark,
    );
    let timing = format!("{} / {} ms", p.main_delay_ms, p.delay_ms);
    for (i, (label, value)) in [
        (t!("R5 command"), super::preset_action_label(p.main.label())),
        (t!("Subcommand"), super::preset_action_label(p.sub.label())),
        (
            t!("Primary / secondary start"),
            timing.as_str(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let y = header.bottom() + i as f32 * 1.65 * row;
        text(parent, y + 0.44 * row, label, 22.0, muted);
        text(parent, y + 0.99 * row, value, 29.0, ink);
    }
    let back = sheet.back();
    if failed {
        let notice = Rect::from_min_max(
            pos2(parent.left() + 29.0 * u, (back.top() - 0.92 * row).max(header.bottom())),
            pos2(parent.right() - 29.0 * u, (back.top() - 6.0 * u).max(header.bottom() + 1.0)),
        );
        let galley = choice_caption(&canvas, notice, t!("Not saved; the binding is unchanged."), 24.0 * u);
        canvas.with_clip_rect(clip.intersect(notice)).galley(
            pos2(notice.left(), notice.center().y - galley.size().y * 0.5),
            galley,
            ink,
        );
    }
    let back_id = base.with("back");
    let key = |i: usize| base.with(i);
    let selected = MODES
        .iter()
        .position(|mode| *mode == p.press)
        .expect("all R5 press modes");
    if first
        || !focus
            .current
            .is_some_and(|id| id == back_id || (0..MODES.len()).any(|i| key(i) == id))
    {
        focus.current = Some(key(selected));
    }
    // Same-frame directional movement cannot also commit the newly focused mode.
    let moved = focus.moved || focus.last_dir.is_some();
    let mut pick = FrameChoice::Empty;
    // Register the adjacent parent Back row as a separate navigation zone so
    // D-pad Left reaches Back from every press mode, not only the bottom row.
    let back_hit = focus.item(ui, back_id, back, clip, Place::Bar);
    if back_hit.focused {
        focus.hide_ring();
        canvas.rect_filled(back, 0, Color32::WHITE);
    }
    choice_text(
        back,
        t!("Back to R5 commands"),
        29.0,
        if back_hit.focused { dark } else { ink },
    );
    for (i, mode) in MODES.into_iter().enumerate() {
        let r = sheet.choice(i);
        let hit = focus.item(ui, key(i), r, clip, Place::Page);
        let color = if hit.focused { dark } else { ink };
        if hit.focused {
            focus.hide_ring();
            canvas.rect_filled(r, 0, Color32::WHITE);
        }
        choice_text(r, r5_press_label(mode), 30.0, color);
        if i == selected {
            canvas.text(
                pos2(r.right() - 28.0 * u, r.center().y),
                Align2::RIGHT_CENTER,
                icons::CHECK,
                w::font(24.0 * u),
                color,
            );
        }
        if !moved && hit.activated {
            pick.offer(Intent::Pick(mode));
        }
    }
    // Register only the dim backdrop. A raw release position is not an
    // owned backdrop click (the gesture may have begun on a command card).
    let outside = [
        Rect::from_min_max(clip.min, pos2(clip.right(), parent.top())),
        Rect::from_min_max(pos2(clip.left(), parent.bottom()), clip.max),
        Rect::from_min_max(pos2(clip.left(), parent.top()), parent.left_bottom()),
        Rect::from_min_max(
            pos2(choices.right(), parent.top()),
            pos2(clip.right(), parent.bottom()),
        ),
        Rect::from_min_max(parent.right_top(), choices.right_top()),
        Rect::from_min_max(choices.left_bottom(), pos2(choices.right(), parent.bottom())),
    ];
    let strips = outside.map(|r| r.intersect(clip));
    let first_pass = ui.ctx().current_pass_index() == 0;
    let frame = ui.ctx().cumulative_frame_nr();
    let witness_key = base.with(("press-backdrop-gesture", ui.layer_id(), ui.ctx().viewport_id()));
    let (events, primary_down) = ui.input(|i| (i.events.clone(), i.pointer.primary_down()));
    // Keep geometry/generation and the press origin independent from egui
    // response slop. A discarded or later pass cannot spend a gesture.
    let discard = ui.ctx().will_discard();
    let release = if first_pass {
        ui.ctx().data_mut(|d| {
            let witness = d.get_temp_mut_or_default::<BackdropGesture>(witness_key);
            witness.observe(frame, [parent, choices, clip], &strips,
                ready && active && !discard, &events, primary_down)
        })
    } else { None };
    let mut dismissed = false;
    for (i, visible) in strips.into_iter().enumerate() {
        if visible.is_positive() {
            let clicked = ui.interact(visible, base.with(("press-backdrop", i)), Sense::click()).clicked();
            dismissed |= clicked && release == Some(i);
        }
    }
    // active includes the W49 enabled gate as well as full visibility,
    // finite complete geometry and current input focus. Neither the later
    // pass nor a discarded frame can return Back or pick a mode.
    let escape = ui.input(|i| i.events.iter().any(|event| matches!(
        event,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. }
    )));
    if !ready || !active || !first_pass || ui.ctx().will_discard() {
        None
    } else if (!moved && back_hit.activated) || dismissed || escape {
        Some(Intent::Back)
    } else {
        pick.unique()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w196_gap10_stacked_panels_fit_both_visual_and_input_bounds() {
        for u in [0.5, 1.0] {
            let screen = Rect::from_min_size(pos2(12.0, 7.0), vec2(1920.0, 1080.0) * u);
            let s = Sheet::fit(screen, screen.shrink(70.0 * u), u).unwrap();
            assert_eq!(s.parent.right(), s.choices.left());
            assert!((s.parent.width() / u - 532.0).abs() < 0.01);
            assert!((s.choices.top() - s.parent.top() - 132.0 * u).abs() < 0.01);
            for i in 0..MODES.len() {
                assert!(s.choices.contains_rect(s.choice(i)));
                if i > 0 {
                    assert_eq!(s.choice(i - 1).bottom(), s.choice(i).top());
                }
            }
            assert!(Sheet::fit(screen, screen.shrink(280.0 * u), u).is_none());
        }
        assert!(Sheet::fit(Rect::NOTHING, Rect::NOTHING, f32::NAN).is_none());
    }

    #[test]
    fn w48_refitted_sheet_blocks_all_passes_and_rekeys_returning_geometry() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let a = Sheet::fit(screen, screen, 1.0).unwrap();
        let b = Sheet::fit(screen, screen, 0.9).unwrap();
        let mut input = SheetInput::default();
        let (first, armed) = input.observe(10, a);
        assert!(!armed);
        assert_eq!(input.observe(10, a), (first, false));
        assert_eq!(input.observe(11, a), (first, true));
        let (refit, armed) = input.observe(12, b);
        assert_ne!(refit, first);
        assert!(!armed);
        let (returned, armed) = input.observe(13, a);
        assert_ne!(returned, first);
        assert!(!armed);
        assert_eq!(input.observe(14, a), (returned, true));
        assert_ne!(input.observe(16, a), (returned, true));
    }

    #[test]
    fn w196_gap10_confirmation_preserves_legacy_and_rejects_unsupported_or_stale_sources() {
        let mut store = GameControllerConfigStore::default();
        let mut cfg = store.get(42);
        cfg.back_paddles.r5 = "B".into();
        assert!(store.set(42, cfg.clone()));
        let no_write =
            |_: &GameControllerConfigStore| -> std::io::Result<()> { panic!("unexpected write") };
        assert!(confirm(&mut store, 42, &cfg, R5Press::Regular, no_write));
        assert_eq!(store.get(42), cfg);
        assert!(!confirm(&mut store, 0, &cfg, R5Press::Double, no_write));
        let mut newer = cfg.clone();
        newer.back_paddles.r5 = "X".into();
        assert!(store.set(42, newer.clone()));
        assert!(!confirm(&mut store, 42, &cfg, R5Press::Long, no_write));
        newer.back_paddles.r5 = "Quick Access".into();
        assert!(store.set(42, newer.clone()));
        assert!(!supported(&newer));
        assert!(!confirm(&mut store, 42, &newer, R5Press::Double, no_write));
        assert_eq!(store.get(42), newer);
        newer.r5_program = Some(R5Program {
            duration_ms: 0,
            ..Default::default()
        });
        assert!(store.set(42, newer.clone()));
        assert!(!supported(&newer)); // Never implicitly normalize an unreviewed field.
        assert!(!confirm(&mut store, 42, &newer, R5Press::Double, no_write));
    }

    #[test]
    fn w196_gap10_regular_changes_one_field_only_after_successful_write() {
        let mut store = GameControllerConfigStore::default();
        let mut other = store.get(78);
        other.back_paddles.r5 = "A".into();
        assert!(store.set(78, other.clone()));
        let mut cfg = store.get(77);
        let old = R5Program {
            press: R5Press::ChordLb,
            main: R5Button::X,
            sub: R5Button::A,
            main_delay_ms: 150,
            main_duration_ms: 200,
            delay_ms: 350,
            duration_ms: 450,
        };
        cfg.r5_program = Some(old);
        assert!(store.set(77, cfg.clone()));
        assert!(!confirm(&mut store, 77, &cfg, R5Press::Regular, |_| Err(
            std::io::Error::other("not written")
        )));
        assert_eq!(store.get(77), cfg);
        let mut expected = cfg.clone();
        expected.r5_program = Some(R5Program {
            press: R5Press::Regular,
            ..old
        });
        assert!(confirm(&mut store, 77, &cfg, R5Press::Regular, |s| {
            assert_eq!(s.get(77), expected);
            Ok(())
        }));
        assert_eq!(store.get(77), expected);
        assert_eq!(store.get(78), other);
    }


    #[test]
    fn w50_gap10_backdrop_witness_retires_refit_loss_and_duplicate_release() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let sheet = Sheet::fit(screen, screen, 1.0).unwrap();
        let geometry = [sheet.parent, sheet.choices, screen];
        let mut strips = [Rect::NOTHING; 6];
        strips[0] = Rect::from_min_max(pos2(screen.left(), sheet.parent.top()), sheet.parent.left_bottom());
        let inside = pos2(sheet.parent.left() + 1.0, sheet.parent.top() + 20.0);
        let outside = pos2(sheet.parent.left() - 1.0, inside.y);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut w = BackdropGesture::default();
        assert_eq!(w.observe(1, geometry, &strips, true, &[], false), None);
        assert_eq!(w.observe(2, geometry, &strips, true, &[button(inside, true)], true), None);
        assert_eq!(w.observe(3, geometry, &strips, true, &[button(outside, false)], false), None);
        assert_eq!(w.observe(4, geometry, &strips, true, &[button(outside, true)], true), None);
        assert_eq!(w.observe(5, geometry, &strips, false, &[], true), None);
        assert_eq!(w.observe(6, geometry, &strips, true, &[button(outside, false)], false), None);
        assert_eq!(w.observe(7, geometry, &strips, true, &[button(outside, true)], true), None);
        let refit = [geometry[0].translate(vec2(3.0, 0.0)), geometry[1], geometry[2]];
        assert_eq!(w.observe(8, refit, &strips, true, &[button(outside, false)], false), None);
        assert_eq!(w.observe(9, geometry, &strips, true, &[], false), None);
        assert_eq!(w.observe(10, geometry, &strips, true, &[button(outside, true)], true), None);
        assert_eq!(w.observe(11, geometry, &strips, true, &[egui::Event::PointerMoved(inside)], true), None);
        assert_eq!(w.observe(12, geometry, &strips, true, &[button(outside, false)], false), None);
        assert_eq!(w.observe(13, geometry, &strips, true, &[button(outside, true)], true), None);
        assert_eq!(w.observe(14, geometry, &strips, true, &[button(outside, false)], false), Some(0));
        assert_eq!(w.observe(14, geometry, &strips, true, &[button(outside, false)], false), None);
    }

    #[test]
    fn w51_gap10_backdrop_native_touch_end_preserves_only_the_owned_release() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let sheet = Sheet::fit(screen, screen, 1.0).unwrap();
        let geometry = [sheet.parent, sheet.choices, screen];
        let mut strips = [Rect::NOTHING; 6];
        strips[0] = Rect::from_min_max(
            pos2(screen.left(), sheet.parent.top()), sheet.parent.left_bottom(),
        );
        let at = strips[0].center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let touch = |phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: at, force: None,
        };
        let down = [touch(egui::TouchPhase::Start), egui::Event::PointerMoved(at), button(true)];
        let up = [touch(egui::TouchPhase::End), button(false), egui::Event::PointerGone];
        let mut witness = BackdropGesture::default();
        assert_eq!(witness.observe(1, geometry, &strips, true, &[], false), None);
        assert_eq!(witness.observe(2, geometry, &strips, true, &down, true), None);
        for frame in 3..12 {
            assert_eq!(witness.observe(frame, geometry, &strips, true, &[], true), None);
        }
        assert_eq!(witness.observe(12, geometry, &strips, true, &up, false), Some(0));
        assert_eq!(witness.observe(12, geometry, &strips, true, &up, false), None);
        assert_eq!(witness.observe(13, geometry, &strips, true, &up, false), None);

        for (index, invalid) in [
            vec![egui::Event::PointerGone, button(false)],
            vec![egui::Event::PointerGone, button(false), egui::Event::PointerGone],
            vec![button(false), egui::Event::WindowFocused(false)],
            vec![button(false), touch(egui::TouchPhase::Cancel), egui::Event::PointerGone],
            vec![button(false), button(false), egui::Event::PointerGone],
        ].iter().enumerate() {
            let frame = 14 + 2 * index as u64;
            assert_eq!(witness.observe(frame, geometry, &strips, true, &down, true), None);
            assert_eq!(witness.observe(frame + 1, geometry, &strips, true, invalid, false), None);
        }
    }

    #[test]
    fn w38_gap10_backdrop_release_only_cancels_its_own_gesture() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(30.0).family, fallback);
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let sheet = Sheet::fit(screen, screen, 1.0).unwrap();
        let base = Id::unique("w38-press-backdrop");
        let mut focus = Focus::default();
        let mut frame = |events| {
            let mut out = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    out = draw(
                        ui, &mut focus, sheet, screen, base, R5Program::default(), false, true,
                        false,
                    );
                },
            );
            textures.finish(&mut output);
            out
        };
        let y = sheet.parent.top() + 20.0;
        let inside = pos2(sheet.parent.left() + 1.0, y);
        let outside = pos2(sheet.parent.left() - 1.0, y);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(vec![]), None);
        assert_eq!(
            frame(vec![egui::Event::PointerMoved(inside), button(inside, true)]),
            None
        );
        assert_eq!(
            frame(vec![egui::Event::PointerMoved(outside), button(outside, false)]),
            None
        );
        assert_eq!(frame(vec![button(outside, true)]), None);
        assert_eq!(
            frame(vec![button(outside, false), egui::Event::PointerGone]),
            Some(Intent::Back)
        );
    }

    #[test]
    fn m24s_gap10_long_choice_caption_stays_inside_action_and_check_lane() {
        for scale in [1.0,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0*scale,1080.0*scale));
            let sheet=Sheet::fit(screen,screen,scale).unwrap();
            let row=sheet.choice(2);
            let bounds=Rect::from_min_max(pos2(row.left()+29.0*scale,row.top()+8.0*scale),
                pos2(row.right()-63.0*scale,row.bottom()-8.0*scale));
            let caption="Long press \u{957f}\u{6309} \u{0414}\u{043b}\u{0438}\u{043d}\u{043d}\u{043e}\u{0435} \u{043d}\u{0430}\u{0436}\u{0430}\u{0442}\u{0438}\u{0435}";
            let mut galleys = Vec::new();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                galleys.push(choice_caption(ui.painter(),bounds,caption,30.0*scale));
            });
            textures.finish(&mut out);
            assert!(!galleys.is_empty());
            for galley in galleys {
                assert_eq!(galley.job.text,caption);
                assert!(!galley.elided && galley.size().x<=bounds.width() && galley.size().y<=bounds.height());
                assert!(row.contains_rect(bounds) && bounds.right()<row.right()-28.0*scale);
            }
        }
    }

    #[test]
    fn w196_gap10_focus_is_not_confirmation_and_entry_press_cannot_bleed_through() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Headless egui has no product font installation; bind a test font to
        // the real medium family. Layout/focus/hit testing still run in egui.
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(30.0).family, fallback);
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let sheet = Sheet::fit(screen, screen, 1.0).unwrap();
        let base = Id::unique("w196-press-test");
        let mut focus = Focus::default();
        let p = R5Program {
            press: R5Press::Long,
            ..Default::default()
        };
        let mut frame = |first, ready, nav, press, override_id| {
            let mut out = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    if let Some(id) = override_id {
                        focus.current = Some(id);
                    }
                    focus.begin(ui, nav, press);
                    out = draw(ui, &mut focus, sheet, screen, base, p, first, ready, false);
                },
            );
            textures.finish(&mut output);
            (out, focus.current)
        };
        assert_eq!(
            frame(true, false, None, true, None),
            (None, Some(base.with(2usize)))
        );
        assert_eq!(
            frame(
                false,
                true,
                Some(crate::bigpicture::focus::Dir::Down),
                false,
                None
            ),
            (None, Some(base.with(3usize)))
        );
        assert_eq!(
            frame(false, true, None, true, None).0,
            Some(Intent::Pick(R5Press::Start))
        );
        assert_eq!(
            frame(false, true, None, true, Some(base.with(0usize))).0,
            Some(Intent::Pick(R5Press::Regular))
        );
        assert_eq!(
            frame(false, true, None, true, Some(base.with("back"))).0,
            Some(Intent::Back)
        );
    }

    #[test]
    fn m28j_gap10_asymmetric_fit_same_frame_dpad_confirm_and_long_header() {
        // Asymmetric header/footer viewport where the sheet fits vertically if clamped.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let visible = Rect::from_min_max(pos2(0.0, 100.0), pos2(1280.0, 680.0));
        let sheet = Sheet::fit(screen, visible, 0.72).expect("asymmetric visible viewport fits");
        assert!(visible.contains_rect(sheet.parent.union(sheet.choices)));
        assert!(screen.contains_rect(sheet.parent.union(sheet.choices)));
        assert_eq!(sheet.parent.right(), sheet.choices.left());
        // Too-short visible viewport still declines cleanly.
        assert!(Sheet::fit(screen, Rect::from_min_max(pos2(0.0, 120.0), pos2(1280.0, 600.0)), 0.72).is_none());

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let base = Id::unique("m28j-press-nav");
        let mut focus = Focus::default();
        let p = R5Program { press: R5Press::ChordLb, ..Default::default() };
        let mut frame = |first, ready, nav, press| {
            let mut out = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, nav, press);
                    out = draw(ui, &mut focus, sheet, visible, base, p, first, ready, true);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            (out, focus.current)
        };
        assert_eq!(frame(true, false, None, false), (None, Some(base.with(5usize))));
        // Same-frame D-pad Up + confirm moves focus to Release without committing it.
        assert_eq!(
            frame(false, true, Some(crate::bigpicture::focus::Dir::Up), true),
            (None, Some(base.with(4usize)))
        );
        // Clean confirm on the next frame commits Release.
        assert_eq!(frame(false, true, None, true).0, Some(Intent::Pick(R5Press::Release)));
        // D-pad Left reaches Back from non-overlapping upper rows, and Right returns to choices.
        assert_eq!(
            frame(false, true, Some(crate::bigpicture::focus::Dir::Left), false),
            (None, Some(base.with("back")))
        );
        assert_eq!(
            frame(false, true, Some(crate::bigpicture::focus::Dir::Right), false),
            (None, Some(base.with(5usize)))
        );
        assert_eq!(
            frame(false, true, Some(crate::bigpicture::focus::Dir::Left), false),
            (None, Some(base.with("back")))
        );
        assert_eq!(frame(false, true, None, true).0, Some(Intent::Back));
    }

    #[test]
    fn m29e_gap10_repeated_escape_and_scale_refit_keep_bounds_and_drain_input() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let p = R5Program { press: R5Press::Double, ..Default::default() };
        let base = Id::unique("m29e-press-scale");
        let mut focus = Focus::default();
        let mut input = SheetInput::default();
        let esc = |pressed, repeat| egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed, repeat,
            modifiers: egui::Modifiers::NONE,
        };
        let mut run = |frame_nr: u64, screen: Rect, visible: Rect, u: f32, events: Vec<egui::Event>, press: bool| {
            let sheet = Sheet::fit(screen, visible, u).expect("sheet fits");
            let (generation, stable) = input.observe(frame_nr, sheet);
            let mut out = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), events, focused: true, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, press);
                    out = draw(ui, &mut focus, sheet, visible, base.with(generation), p, !stable, stable, true);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            (sheet, stable, out)
        };
        let s1 = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let (_, stable, out) = run(1, s1, s1, 1.0, vec![esc(true, false)], true);
        assert!(!stable && out.is_none());
        // Held Escape OS repeat cannot close the press flyout.
        let (_, stable, out) = run(2, s1, s1, 1.0, vec![esc(true, true)], false);
        assert!(stable && out.is_none());
        // Scale refit (1.0 -> 1.42 -> 1.5) rekeys and drains the refit frame.
        for (idx, u) in [1.42_f32, 1.5].into_iter().enumerate() {
            let f0 = 3 + (idx as u64) * 2;
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0 * u, 1080.0 * u));
            let visible = Rect::from_min_max(pos2(0.0, 40.0 * u), pos2(screen.right(), screen.bottom() - 42.0 * u));
            let (sheet, stable, out) = run(f0, screen, visible, u, vec![esc(false, false), esc(true, false)], true);
            assert!(!stable && out.is_none());
            assert!(visible.contains_rect(sheet.parent.union(sheet.choices)));
            assert!(sheet.parent.right() == sheet.choices.left());
            let (_, stable, out) = run(f0 + 1, screen, visible, u, vec![esc(false, false), esc(true, false)], false);
            assert!(stable && out == Some(Intent::Back));
        }
    }
}
