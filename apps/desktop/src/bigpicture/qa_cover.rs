//! Anonymous Game Mode cover diagnostics for the existing QA state writer.
//! These counters describe egui paint passes, not compositor presentations.

use egui::{Painter, Rect, Shape};
use std::cell::Cell;
use ui::widgets::CoverStatus;

#[derive(Clone, Copy, serde::Serialize)]
pub(super) struct Hero {
    active_id: Option<u32>,
    previous_id: Option<u32>,
    scale: f32,
    direction: i8,
    alpha: f32,
    slide_css_px: f32,
}

#[derive(Clone, Copy, serde::Serialize)]
struct OutgoingHero {
    direction: i8,
    slide_css_px: f32,
    switch_scale: f32,
    alpha: f32,
}

fn hero_frame(pass: u64) -> Report {
    let mut frame = FRAME.get();
    if frame.hero_pass != Some(pass) {
        frame.hero = None;
        frame.hero_outgoing = None;
        frame.hero_pass = Some(pass);
    }
    frame
}

pub(super) fn hero_outgoing(pass: u64, direction: i8, slide_css_px: f32, switch_scale: f32, alpha: f32) {
    let mut frame = hero_frame(pass);
    frame.hero_outgoing = Some(OutgoingHero { direction, slide_css_px, switch_scale, alpha });
    FRAME.set(frame);
}

/// Record parameters actually passed to the active Hero mesh on this paint.
/// Never retain local app IDs, paths, asset names or account identifiers.
pub(super) fn hero(
    pass: u64,
    active: u32,
    previous: Option<u32>,
    scale: f32,
    direction: i8,
    alpha: f32,
    slide_css_px: f32,
) {
    let mut frame = hero_frame(pass);
    let public = |id: &u32| (1..0x8000_0000).contains(id);
    frame.hero = Some(Hero {
        active_id: Some(active).filter(public),
        previous_id: previous.filter(public),
        scale,
        direction,
        alpha,
        slide_css_px,
    });
    FRAME.set(frame);
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct Report {
    route: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero: Option<Hero>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero_pass: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero_outgoing: Option<OutgoingHero>,
    paint_count: u64,
    card_count: u64,
    ready_count: u64,
    loading_count: u64,
    resident_count: u64,
    missing_count: u64,
    title_count: u64,
    title_during_loading_count: u64,
    last_title_during_loading_paint: Option<u64>,
    focused_app_id: Option<u32>,
    focus_change_count: u64,
    #[serde(skip)]
    last_focus: Option<u32>,
}

thread_local! {
    static FRAME: Cell<Report> = Cell::new(Report::default());
    static HOME: Cell<Report> = Cell::new(Report::default());
    static LIBRARY: Cell<Report> = Cell::new(Report::default());
}

pub(super) fn begin() {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pass_trace::begin();
    FRAME.set(Report::default());
}

pub(super) fn finish(tab: super::Tab) -> Option<Report> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pass_trace::finish(tab);
    let frame = FRAME.take();
    let home = tab == super::Tab::Home;
    if frame.card_count == 0 && !(home && frame.hero_pass.is_some()) {
        return None;
    }
    let (route, cell) = match tab {
        super::Tab::Home => ("Home", &HOME),
        super::Tab::Library => ("Library", &LIBRARY),
        _ => return None,
    };
    let mut total = cell.get();
    total.route = route;
    total.hero = frame.hero.filter(|_| home);
    total.hero_pass = frame.hero_pass.filter(|_| home);
    total.hero_outgoing = frame.hero_outgoing.filter(|_| home);
    if frame.card_count == 0 {
        // Mesh-only observations must not advance the cover counters.
        total.focused_app_id = None;
        return Some(total);
    }
    total.paint_count += 1;
    total.card_count += frame.card_count;
    total.ready_count += frame.ready_count;
    total.loading_count += frame.loading_count;
    total.resident_count += frame.resident_count;
    total.missing_count += frame.missing_count;
    total.title_count += frame.title_count;
    total.title_during_loading_count += frame.title_during_loading_count;
    if frame.title_during_loading_count != 0 {
        total.last_title_during_loading_paint = Some(total.paint_count);
    }
    total.focused_app_id = frame.focused_app_id;
    if let Some(app) = frame.focused_app_id {
        if total.last_focus.is_some_and(|last| last != app) {
            total.focus_change_count += 1;
        }
        total.last_focus = Some(app);
    }
    cell.set(total);
    Some(total)
}

// Inspect only the shapes emitted by the cover painter. No title, URI,
// user/account identifier, or shortcut ID is retained or serialized.
pub(super) struct Probe {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    trace: Option<pass_trace::Stamp>,
    first: usize,
    clip: Rect,
    focused: Option<u32>,
}

fn has_text(shape: &Shape, clip: Rect) -> bool {
    match shape {
        Shape::Vec(parts) => parts.iter().any(|part| has_text(part, clip)),
        Shape::Text(text) => {
            !text.galley.text().trim().is_empty()
                && text.galley.text() != ui::icons::CONTROLLER
                && text.visual_bounding_rect().intersect(clip).is_positive()
        }
        _ => false,
    }
}

impl Probe {
    pub(super) fn start(p: &Painter, shown: Rect, app: u32, focused: bool) -> Option<Self> {
        let clip = p.clip_rect().intersect(shown);
        if !clip.is_positive() {
            return None;
        }
        let first = p
            .ctx()
            .graphics(|g| g.get(p.layer_id()).map_or(0, |l| l.next_idx().0));
        Some(Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            trace: pass_trace::stamp(p, focused),
            first,
            clip,
            focused: (focused && (1..0x8000_0000).contains(&app)).then_some(app),
        })
    }

    pub(super) fn record(self, p: &Painter, status: CoverStatus, resident: bool) {
        let title = p.ctx().graphics(|g| {
            g.get(p.layer_id()).is_some_and(|list| {
                list.all_entries().skip(self.first).any(|entry| {
                    let clip = self.clip.intersect(entry.clip_rect);
                    clip.is_positive() && has_text(&entry.shape, clip)
                })
            })
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(stamp) = self.trace {
            pass_trace::record(stamp, p, status, resident, title);
        }
        let mut frame = FRAME.get();
        frame.card_count += 1;
        if self.focused.is_some() {
            frame.focused_app_id = self.focused;
        }
        if title {
            frame.title_count += 1;
        }
        match status {
            CoverStatus::Ready => frame.ready_count += 1,
            CoverStatus::Loading => {
                frame.loading_count += 1;
                if resident {
                    frame.resident_count += 1;
                }
                if title {
                    frame.title_during_loading_count += 1;
                }
            }
            CoverStatus::Missing => frame.missing_count += 1,
        }
        FRAME.set(frame);
    }
}

// Collect independently of the legacy JSON counters. All card indices are local
// to one root egui draw pass: bit 0 is the first clipped Probe::record call.
// No app/texture ID, user text, URI or card geometry is part of this record.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod pass_trace {
    use super::CoverStatus;

    #[derive(Clone, Copy)]
    pub(super) struct Stamp {
        epoch: u64,
        pass: u64,
        focused: bool,
    }

    #[derive(Default)]
    struct Cards {
        pass: u64,
        kept: u32,
        dropped: u64,
        dropped_focus: bool,
        focus: u32,
        loading: u32,
        ready: u32,
        missing: u32,
        resident: u32,
        title: u32,
    }

    impl Cards {
        fn push(&mut self, focused: bool, status: CoverStatus, resident: bool, title: bool) {
            // Fixed-width integer masks also survive a JSON/JS number round trip.
            if self.kept == u32::BITS {
                self.dropped = self.dropped.saturating_add(1);
                self.dropped_focus |= focused;
                return;
            }
            let bit = 1u32 << self.kept;
            self.kept += 1;
            match status {
                CoverStatus::Loading => self.loading |= bit,
                CoverStatus::Ready => self.ready |= bit,
                CoverStatus::Missing => self.missing |= bit,
            }
            if focused { self.focus |= bit; }
            if resident { self.resident |= bit; }
            if title { self.title |= bit; }
        }
    }

    enum End {
        Draw(Cards),
        Mixed(u64, u64),
    }

    #[derive(Default)]
    struct Window {
        active: bool,
        epoch: u64,
        row: Option<Cards>,
        mixed: Option<(u64, u64)>,
        last_emitted: Option<u64>,
    }

    impl Window {
        fn begin(&mut self, active: bool) {
            self.epoch = self.epoch.wrapping_add(1);
            self.active = active;
            self.row = None;
            self.mixed = None;
        }

        fn stamp(&self, root: bool, pass: u64, focused: bool) -> Option<Stamp> {
            (self.active && root).then_some(Stamp { epoch: self.epoch, pass, focused })
        }

        fn record(&mut self, stamp: Stamp, root: bool, pass: u64, status: CoverStatus, resident: bool, title: bool) {
            if !self.active || !root || stamp.epoch != self.epoch || self.mixed.is_some() {
                return;
            }
            let first = self.row.as_ref().map_or(stamp.pass, |row| row.pass);
            if first != pass || stamp.pass != pass {
                self.mixed = Some((if first != pass { first } else { stamp.pass }, pass));
                return;
            }
            let row = self.row.get_or_insert_with(|| Cards { pass, ..Cards::default() });
            row.push(stamp.focused, status, resident, title);
        }

        fn finish(&mut self, allowed_route: bool) -> Option<End> {
            self.active = false;
            let row = self.row.take();
            let mixed = self.mixed.take();
            if !allowed_route { return None; }
            if let Some((first, other)) = mixed { return Some(End::Mixed(first, other)); }
            let row = row?;
            if self.last_emitted == Some(row.pass) { return None; }
            self.last_emitted = Some(row.pass);
            Some(End::Draw(row))
        }
    }

    // Never enable from a generic env flag alone. The caller already brackets
    // the existing QA capture, suppresses private/modal pages and scopes finish
    // to the page just painted. Only the real painter can supply the pass number.
    fn opted_in(session: bool, flag: impl FnOnce() -> Option<std::ffi::OsString>) -> bool {
        session && flag().as_deref() == Some(std::ffi::OsStr::new("1"))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mod live {
        use super::*;
        use egui::{Painter, ViewportId};
        use std::cell::RefCell;

        thread_local! { static WINDOW: RefCell<Window> = RefCell::new(Window::default()); }

        pub(in super::super) fn begin() {
            let active = opted_in(client::store::qa_transfers_active(), || {
                std::env::var_os("AURORA_QA_PRESENT")
            });
            WINDOW.with(|w| w.borrow_mut().begin(active));
        }

        pub(in super::super) fn stamp(p: &Painter, focused: bool) -> Option<Stamp> {
            WINDOW.with(|w| {
                let w = w.borrow();
                if !w.active { return None; }
                let ctx = p.ctx();
                w.stamp(ctx.viewport_id() == ViewportId::ROOT, ctx.cumulative_pass_nr(), focused)
            })
        }

        pub(in super::super) fn record(stamp: Stamp, p: &Painter, status: CoverStatus, resident: bool, title: bool) {
            let ctx = p.ctx();
            WINDOW.with(|w| w.borrow_mut().record(
                stamp, ctx.viewport_id() == ViewportId::ROOT, ctx.cumulative_pass_nr(), status, resident, title,
            ));
        }

        // This fixture observes the production Probe, but neither enables a real
        // QA session nor publishes a tracing event.
        #[cfg(test)]
        #[test]
        fn actual_probe_keeps_anonymous_focus_even_when_legacy_id_is_private() {
            use super::super::Probe;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::super::begin();
                WINDOW.with(|w| w.borrow_mut().begin(true));
                let p = ui.painter();
                let rect = egui::Rect::from_min_size(egui::pos2(20., 20.), egui::vec2(90., 60.));
                let probe = Probe::start(p, rect, 0x8000_0001, true).unwrap();
                p.text(rect.center(), egui::Align2::CENTER_CENTER, "fixture",
                    egui::FontId::proportional(14.), egui::Color32::WHITE);
                probe.record(p, CoverStatus::Loading, true);
                let Some(End::Draw(c)) = WINDOW.with(|w| w.borrow_mut().finish(true)) else {
                    panic!("missing root cover record");
                };
                assert_eq!(c.pass, p.ctx().cumulative_pass_nr());
                assert_eq!((c.kept, c.focus, c.loading, c.resident, c.title), (1, 1, 1, 1, 1));
                assert!(super::super::FRAME.take().focused_app_id.is_none());
            });
            textures.finish(&mut output);
        }

        pub(in super::super) fn finish(tab: super::super::super::Tab) {
            use super::super::super::Tab;
            let route = match tab { Tab::Home => Some("Home"), Tab::Library => Some("Library"), _ => None };
            let end = WINDOW.with(|w| w.borrow_mut().finish(route.is_some()));
            match (route, end) {
                (Some(route), Some(End::Draw(c))) => tracing::info!(
                    route, egui_pass = c.pass, kept = c.kept, dropped = c.dropped,
                    dropped_focus = c.dropped_focus, focus_mask = c.focus, loading_mask = c.loading,
                    ready_mask = c.ready, missing_mask = c.missing, resident_mask = c.resident,
                    title_mask = c.title, "qa_cover_draw_pass"
                ),
                (Some(route), Some(End::Mixed(first, other))) => tracing::warn!(
                    route, first_pass = first, other_pass = other, "qa_cover_draw_gap"
                ),
                _ => {}
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) use live::{begin, finish, record, stamp};

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::ffi::OsString;
        use CoverStatus::{Loading, Missing, Ready};

        #[test]
        fn only_explicit_session_root_and_current_window_can_emit_once() {
            for flag in [None, Some(""), Some("0"), Some("true"), Some("01")] {
                assert!(!opted_in(true, || flag.map(OsString::from)));
            }
            assert!(!opted_in(false, || panic!("must not inspect the opt-in without a session")));
            let mut w = Window::default();
            assert!(w.stamp(true, 17, true).is_none());
            w.begin(opted_in(true, || Some(OsString::from("1"))));
            assert!(w.stamp(false, 17, true).is_none());
            let stale = w.stamp(true, 17, true).unwrap();
            w.begin(true);
            let fresh = w.stamp(true, 17, false).unwrap();
            w.record(stale, true, 17, Ready, true, true);
            w.record(fresh, false, 17, Ready, true, true);
            assert!(w.finish(true).is_none());
            w.begin(true);
            let s = w.stamp(true, 17, false).unwrap();
            w.record(s, true, 17, Loading, true, false);
            w.record(w.stamp(true, 17, true).unwrap(), true, 17, Missing, false, true);
            w.record(s, true, 17, Ready, false, false);
            let Some(End::Draw(c)) = w.finish(true) else { panic!("missing draw"); };
            assert_eq!((c.pass, c.kept, c.focus, c.loading, c.missing, c.ready, c.resident, c.title), (17, 3, 2, 1, 2, 4, 1, 2));
            assert!(w.finish(true).is_none());
            w.begin(true);
            let dup = w.stamp(true, 17, false).unwrap();
            w.record(dup, true, 17, Ready, false, false);
            assert!(w.finish(true).is_none());
        }

        #[test]
        fn mixed_pass_or_other_route_is_not_a_cover_witness_and_overflow_is_explicit() {
            let mut w = Window::default();
            w.begin(true);
            let s = w.stamp(true, 8, false).unwrap();
            w.record(s, true, 8, Ready, false, false);
            let later = w.stamp(true, 9, false).unwrap();
            w.record(later, true, 9, Ready, false, false);
            assert!(matches!(w.finish(true), Some(End::Mixed(8, 9))));
            w.begin(true);
            let stale_pass = w.stamp(true, 10, true).unwrap();
            w.record(stale_pass, true, 11, Loading, true, true);
            assert!(matches!(w.finish(true), Some(End::Mixed(10, 11))));
            w.begin(true);
            let s = w.stamp(true, 12, false).unwrap();
            w.record(s, true, 12, Missing, false, false);
            assert!(w.finish(false).is_none());
            w.begin(true);
            for i in 0..34 {
                let s = w.stamp(true, 13, i == 32).unwrap();
                w.record(s, true, 13, Ready, false, false);
            }
            let Some(End::Draw(c)) = w.finish(true) else { panic!("missing draw"); };
            assert_eq!((c.kept, c.ready, c.dropped, c.focus, c.dropped_focus), (32, u32::MAX, 2, 0, true));
            assert_eq!((c.title, c.resident, c.missing, c.loading), (0, 0, 0, 0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Tab;
    use super::*;

    #[test]
    fn w113_hero_pass_keeps_only_emitted_layers_and_never_invents_cover_paints() {
        begin();
        let initial = HOME.get().paint_count;
        hero_outgoing(11, 1, 0., 1., 1.);
        let start = serde_json::to_value(finish(Tab::Home).unwrap()).unwrap();
        assert_eq!(start["hero_pass"], 11);
        assert!(start.get("hero").is_none());
        assert_eq!(start["hero_outgoing"]["alpha"], 1.0);
        assert_eq!(start["paint_count"], initial);
        assert!(finish(Tab::Home).is_none());

        begin();
        hero_outgoing(12, -1, 16., 1.04, 0.5);
        hero(12, 7, Some(0x8000_0077), 1.03, -1, 0.5, 0.);
        let pair = serde_json::to_value(finish(Tab::Home).unwrap()).unwrap();
        assert_eq!(pair["hero_pass"], 12);
        assert_eq!(pair["hero"]["active_id"], 7);
        assert!(pair["hero"]["previous_id"].is_null());
        assert_eq!(pair["hero"]["slide_css_px"], 0.0);
        assert_eq!(pair["hero_outgoing"]["direction"], -1);
        assert_eq!(pair["hero_outgoing"]["slide_css_px"], 16.0);
        assert_eq!(pair["hero_outgoing"].as_object().unwrap().len(), 4);
        assert!((pair["hero_outgoing"]["switch_scale"].as_f64().unwrap() - 1.04).abs() < 1e-5);
        begin();
        hero_outgoing(13, 1, -22., 1.05, 0.25);
        hero(14, 7, None, 1.04, 1, 1., 0.);
        let settled = finish(Tab::Home).unwrap();
        assert_eq!(settled.hero_pass, Some(14));
        assert!(settled.hero.is_some() && settled.hero_outgoing.is_none());
        begin();
        hero_outgoing(15, 1, 0., 1., 1.);
        assert!(finish(Tab::Library).is_none());
        begin();
        assert!(finish(Tab::Home).is_none());
        assert_eq!(HOME.get().paint_count, initial);
    }

    #[test]
    fn cover_report_tracks_clipped_text_fallback_and_focus_per_route_without_titles() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut sample = |app: u32, show: bool, tab: Tab| {
            begin();
            let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let rect = Rect::from_min_size(egui::pos2(20., 20.), egui::vec2(240., 180.));
                let draw = || {
                    p.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Private title",
                        egui::FontId::proportional(14.),
                        egui::Color32::WHITE,
                    )
                };
                draw(); // preexisting labels are not counted
                let probe = Probe::start(p, rect, app, true).unwrap();
                if show {
                    draw();
                }
                probe.record(p, CoverStatus::Loading, !show);
            });
            textures.finish(&mut frame_output);
            finish(tab).unwrap()
        };
        let first = sample(11, false, Tab::Home);
        let second = sample(22, true, Tab::Home);
        assert_eq!(second.paint_count, first.paint_count + 1);
        assert_eq!(
            second.title_during_loading_count,
            first.title_during_loading_count + 1
        );
        assert_eq!(second.focus_change_count, first.focus_change_count + 1);
        assert_eq!(
            second.last_title_during_loading_paint,
            Some(second.paint_count)
        );
        assert_eq!(first.resident_count, second.resident_count);
        assert!(
            !serde_json::to_string(&second)
                .unwrap()
                .contains("Private title")
        );
        let private = sample(0x8000_0022, false, Tab::Library);
        assert_eq!(private.focused_app_id, None);
        assert_eq!(private.route, "Library");
        assert!(finish(Tab::Library).is_none());
    }
}
