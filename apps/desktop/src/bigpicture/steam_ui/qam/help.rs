//! Read-only M4 Guide shortcut sheet. Its seven historical row IDs stay
//! stable, but real host support (not the historical copy) controls visibility.

use client::pads::chords::DEFAULT_FORCE_CLOSE_HOLD_MS;
use egui::{Align2, CornerRadius, Id, Pos2, Rangef, Rect, Stroke, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

use super::super::super::focus::{Focus, Place};
use super::super::super::paint::{self, GlyphFamily};
use super::super::super::steam_skin::{SpPalette, SpTypography};
use super::super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::super::primitives;

#[derive(Clone, Copy)]
pub(crate) struct HelpModel {
    pub family: GlyphFamily,
    pub swap_ab: bool,
    /// ARM Linux's physical Guide+South override from the current Pad handler.
    pub physical_south_quick_access: bool,
    /// The page host supplies these from the actual route and runtime state.
    pub keyboard: bool,
    pub screenshot: bool,
    pub save_clip: bool,
    pub brightness: bool,
    pub magnifier: bool,
    pub open_game_menu: bool,
}

#[derive(Clone, Copy, Debug)]
struct Row {
    key: &'static str,
    glyph: SteamGlyph,
    label: &'static str,
    enabled: bool,
    hold_ms: Option<u64>,
}

/// Select the visual badge from the same face roles as the rest of Big
/// Picture. The glyph painter supplies the family layout; only the physical
/// bridge's role selection above it accounts for a swap.
fn face_badge(role: paint::FaceAction) -> SteamGlyph {
    use paint::FaceAction;
    match role {
        FaceAction::Confirm => SteamGlyph::FaceConfirm,
        FaceAction::Back => SteamGlyph::FaceBack,
        FaceAction::Search => SteamGlyph::FaceX,
        #[cfg(test)]
        FaceAction::Filter => SteamGlyph::FaceY,
    }
}

fn rows(model: &HelpModel) -> [Row; 7] {
    // The current Nintendo fallback already applies the legacy swapped
    // face labels. Families identified independently keep their native labels
    // and require switching the two face glyphs, not rewriting the layout.
    let swap_glyphs = model.swap_ab && model.family != GlyphFamily::Nintendo;
    let (confirm, back) = if swap_glyphs {
        (paint::FaceAction::Back, paint::FaceAction::Confirm)
    } else {
        (paint::FaceAction::Confirm, paint::FaceAction::Back)
    };
    // On the ARM64 physical override, swapped Cancel is the same South bit
    // consumed by Quick Access. Do not advertise an unreachable long hold.
    let can_open_game_menu =
        model.open_game_menu && !(model.swap_ab && model.physical_south_quick_access);
    [
        Row {
            key: "help-chord-0",
            glyph: face_badge(confirm),
            label: t!("Quick Access"),
            enabled: true,
            hold_ms: None,
        },
        Row {
            key: "help-chord-1",
            glyph: face_badge(paint::FaceAction::Search),
            label: t!("On-screen keyboard"),
            enabled: model.keyboard,
            hold_ms: None,
        },
        Row {
            key: "help-chord-2",
            glyph: SteamGlyph::Rb,
            label: t!("Screenshot"),
            enabled: model.screenshot,
            hold_ms: None,
        },
        Row {
            key: "help-chord-3",
            glyph: SteamGlyph::View,
            label: t!("Save 30s clip"),
            enabled: model.save_clip,
            hold_ms: None,
        },
        Row {
            key: "help-chord-4",
            glyph: SteamGlyph::LStick,
            label: t!("Brightness"),
            enabled: model.brightness,
            hold_ms: None,
        },
        Row {
            key: "help-chord-5",
            glyph: SteamGlyph::Lb,
            label: t!("Toggle magnifier"),
            enabled: model.magnifier,
            hold_ms: None,
        },
        Row {
            key: "help-chord-6",
            glyph: face_badge(back),
            label: t!("Open in-game menu"),
            enabled: can_open_game_menu,
            hold_ms: Some(DEFAULT_FORCE_CLOSE_HOLD_MS),
        },
    ]
}

fn guide_width(p: &egui::Painter, family: GlyphFamily, height: f32, s: f32) -> f32 {
    if family == GlyphFamily::Xbox {
        // The shared Steam badge uses "STEAM" for its Xbox fallback.
        // A Guide hint on this family should actually say Guide.
        let label = p.layout_no_wrap(
            family.guide_glyph().to_owned(),
            w::font_bold(height * 0.42),
            SpPalette::FOCUS_INK,
        );
        (label.size().x + height * 0.72).max(height * 1.65)
    } else {
        glyphs::measure_glyph(p, SteamGlyph::Steam, family, height, s)
    }
}

fn paint_guide(p: &egui::Painter, rect: Rect, family: GlyphFamily, s: f32) {
    if family == GlyphFamily::Xbox {
        p.rect_filled(
            rect,
            primitives::corner_radius(rect.height() * 0.5),
            SpPalette::HIGH_EMPHASIS,
        );
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            family.guide_glyph(),
            w::font_bold(rect.height() * 0.42),
            SpPalette::FOCUS_INK,
        );
    } else {
        glyphs::paint_glyph(
            p,
            rect,
            SteamGlyph::Steam,
            family,
            GlyphStyle::FooterLight,
            s,
        );
    }
}

fn chevrons(p: &egui::Painter, x: f32, y: f32, s: f32) {
    // The actual brightness input is stick up/down, not a stick click.
    let stroke = Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_LABEL);
    for (mid, dy) in [(y - 4.0 * s, -2.0 * s), (y + 4.0 * s, 2.0 * s)] {
        p.line_segment([pos2(x - 3.0 * s, mid), pos2(x, mid + dy)], stroke);
        p.line_segment([pos2(x, mid + dy), pos2(x + 3.0 * s, mid)], stroke);
    }
}

/// Content-only renderer. Returns the end of its viewport content, never an
/// action; button/pointer presses on these rows have no command consumer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_help(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    model: &HelpModel,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let clip = clip.intersect(ui.clip_rect());
    let body = ui.painter().with_clip_rect(clip);
    let start = pos2(span.min, start_y);
    let header_h = paint::row_height(36.0, s);
    let end_x = span.max.max(span.min);
    primitives::sp_section_header(
        &body,
        Rect::from_min_max(start, pos2(end_x, start_y + header_h)),
        t!("STEAM Shortcuts"),
        s,
    );
    let mut y = start_y + header_h;

    if model.family == GlyphFamily::Keyboard {
        // No synthesized keyboard Guide combinations.
        return y;
    }
    for row in rows(model).into_iter().filter(|row| row.enabled) {
        let row_h = paint::row_height(52.0, s);
        let rect = Rect::from_min_max(pos2(span.min, y), pos2(end_x, y + row_h));
        let hit = focus.item(
            ui,
            Id::unique(("bp-qa", row.key)),
            rect,
            if active { clip } else { Rect::NOTHING },
            place,
        );
        y = rect.bottom();
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        let p = body.with_clip_rect(visible);
        if hit.focused {
            focus.hide_ring();
            p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
        }
        let divider = Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR);
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), rect.right_bottom()],
            divider,
        );

        let badge_h = (23.0 * s).min(rect.width() * 0.17).max(1.0);
        let guide_w = guide_width(&p, model.family, badge_h, s);
        let glyph_w = glyphs::measure_glyph(&p, row.glyph, model.family, badge_h, s);
        let mut x = rect.left() + 10.0 * s;
        let badge_y = rect.center().y - if row.hold_ms.is_some() { 5.0 * s } else { 0.0 };
        let guide =
            Rect::from_center_size(pos2(x + guide_w * 0.5, badge_y), vec2(guide_w, badge_h));
        paint_guide(&p, guide, model.family, s);
        x = guide.right() + 8.0 * s;
        let plus_center = Pos2::new(x, badge_y);
        let plus_stroke = Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_LABEL);
        for arm in [vec2(3.0 * s, 0.0), vec2(0.0, 3.0 * s)] {
            p.line_segment([plus_center - arm, plus_center + arm], plus_stroke);
        }
        x += 8.0 * s;
        let key = Rect::from_center_size(pos2(x + glyph_w * 0.5, badge_y), vec2(glyph_w, badge_h));
        glyphs::paint_glyph(&p, key, row.glyph, model.family, GlyphStyle::FooterLight, s);
        x = key.right();
        if row.glyph == SteamGlyph::LStick {
            chevrons(&p, x + 5.0 * s, badge_y, s);
            x += 10.0 * s;
        }
        if let Some(hold) = row.hold_ms {
            p.text(
                pos2((guide.left() + key.right()) * 0.5, key.bottom() + 3.0 * s),
                Align2::CENTER_TOP,
                format!("{hold} ms"),
                w::font(10.0 * s),
                SpPalette::LABEL_SUBTEXT,
            );
        }
        x += 10.0 * s;
        paint::wrapped(
            &p,
            pos2(x, rect.top() + 7.0 * s),
            row.label,
            w::font(SpTypography::FIELD_LABEL * s),
            SpPalette::HIGH_EMPHASIS,
            (rect.right() - 10.0 * s - x).max(1.0),
            2,
        );
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Shape;

    fn full() -> HelpModel {
        HelpModel {
            family: GlyphFamily::Xbox,
            swap_ab: false,
            physical_south_quick_access: false,
            keyboard: true,
            screenshot: true,
            save_clip: true,
            brightness: true,
            magnifier: true,
            open_game_menu: true,
        }
    }

    fn id(index: usize) -> Id {
        Id::unique(("bp-qa", format!("help-chord-{index}").as_str()))
    }

    fn has_text(shape: &Shape, text: &str) -> bool {
        match shape {
            Shape::Text(g) => g.galley.job.text == text,
            Shape::Vec(children) => children.iter().any(|child| has_text(child, text)),
            _ => false,
        }
    }

    #[test]
    fn m4_help_chords_keep_active_support_and_arm_swap_collision_truthful() {
        let mut m = full();
        let actual = rows(&m);
        assert!(actual.iter().all(|row| row.enabled));
        assert_eq!(actual[0].glyph, SteamGlyph::FaceConfirm);
        assert_eq!(actual[4].glyph, SteamGlyph::LStick);
        assert_eq!(actual[5].label, t!("Toggle magnifier"));
        assert_eq!(actual[6].label, t!("Open in-game menu"));
        assert_eq!(actual[6].hold_ms, Some(DEFAULT_FORCE_CLOSE_HOLD_MS));

        m.swap_ab = true;
        assert_eq!(rows(&m)[0].glyph, SteamGlyph::FaceBack);
        assert_eq!(rows(&m)[6].glyph, SteamGlyph::FaceConfirm);
        m.family = GlyphFamily::Nintendo;
        assert_eq!(rows(&m)[0].glyph, SteamGlyph::FaceConfirm);
        assert_eq!(rows(&m)[6].glyph, SteamGlyph::FaceBack);

        m.physical_south_quick_access = true;
        assert!(!rows(&m)[6].enabled);
        m.swap_ab = false;
        assert!(rows(&m)[6].enabled);
    }

    #[test]
    fn m4_help_alternates_paint_real_glyphs_and_never_register_unavailable_rows() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 540.0));
        let span = Rangef::new(400.0, 652.0);
        let mut m = full();
        m.save_clip = false;
        m.brightness = false;
        let mut focus = Focus::default();
        let mut y = 0.0;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                focus.current = Some(id(0));
                focus.begin(ui, None, true);
                y = draw_help(
                    ui,
                    &mut focus,
                    screen,
                    span,
                    40.0,
                    1.0,
                    true,
                    Place::Page,
                    &m,
                );
            },
        );
        assert!(focus.exists(id(0)) && focus.exists(id(1)) && focus.exists(id(2)));
        assert!(!focus.exists(id(3)) && !focus.exists(id(4)));
        assert!(focus.exists(id(5)) && focus.exists(id(6)));
        assert!(y > 40.0 && y < screen.bottom());
        for label in [
            t!("Quick Access"),
            t!("Toggle magnifier"),
            "Guide",
            "1500 ms",
        ] {
            assert!(
                out.shapes.iter().any(|shape| has_text(&shape.shape, label)),
                "missing {label}"
            );
        }
        out.textures_delta.clear();

        m.family = GlyphFamily::Keyboard;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                draw_help(
                    ui,
                    &mut focus,
                    screen,
                    span,
                    40.0,
                    1.0,
                    true,
                    Place::Page,
                    &m,
                );
            },
        );
        assert!((0..7).all(|i| !focus.exists(id(i))));
        assert!(
            !out.shapes
                .iter()
                .any(|shape| has_text(&shape.shape, "Guide"))
        );
        out.textures_delta.clear();
    }
}
