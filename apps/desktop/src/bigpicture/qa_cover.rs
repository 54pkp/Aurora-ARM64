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
    FRAME.set(Report::default());
}

pub(super) fn finish(tab: super::Tab) -> Option<Report> {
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
        let sample = |app: u32, show: bool, tab: Tab| {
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
            frame_output.textures_delta.clear();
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
