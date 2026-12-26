//! General's ordinary Odin presentation. No samples, game IDs, saved values or input scripts.
use super::*;

/// Logical section geometry (scales with the physical surface, not the screenshot number).
/// Each band's origin is relative to the previous group; only the pane scrolls.
#[derive(Clone, Copy)]
pub(super) struct Fold {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub s: f32,
}

#[derive(Clone, Copy)]
pub(super) enum Band {
    Title,
    Overlay,
    ResolutionTitle,
    Resolution,
    Internal,
    CloudTitle,
    CloudCopy,
    Cloud,
    Quota,
    LaunchTitle,
    LaunchCopy,
    Launch,
}

impl Band {
    pub(super) fn units(self) -> (f32, f32) {
        // 46u single rows; a dropdown row grows by 19u for its help line.
        let overlay = 82.0;
        let section = overlay + 46.0 + 31.0;
        let resolution = section + 34.0;
        let internal = resolution + 65.0 + 6.0;
        let cloud = internal + 46.0 + 32.0;
        let launch = cloud + 59.0 + 46.0 + 57.0;
        match self {
            Self::Title => (32.0, 32.0),
            Self::Overlay => (overlay, 46.0),
            Self::ResolutionTitle => (section, 28.0),
            Self::Resolution => (resolution, 65.0),
            Self::Internal => (internal, 46.0),
            Self::CloudTitle => (cloud, 28.0),
            Self::CloudCopy => (cloud + 36.0, 19.0),
            Self::Cloud => (cloud + 59.0, 46.0),
            Self::Quota => (cloud + 109.0, 22.0),
            Self::LaunchTitle => (launch, 28.0),
            Self::LaunchCopy => (launch + 36.0, 19.0),
            Self::Launch => (launch + 58.0, 40.0),
        }
    }
}

impl Fold {
    pub(super) fn rect(self, band: Band) -> Rect {
        let (y, h) = band.units();
        Rect::from_min_size(
            pos2(self.left, self.top + y * self.s),
            vec2(self.width, h * self.s),
        )
    }
    pub(super) fn height(self) -> f32 {
        let (y, h) = Band::Launch.units();
        (y + h + 19.0) * self.s
    }
    pub(super) fn text(
        self,
        ui: &Ui,
        clip: Rect,
        band: Band,
        label: &str,
        hint: bool,
        right: bool,
    ) {
        let r = self.rect(band);
        let p = ui.painter().with_clip_rect(clip.intersect(r));
        let (x, align) = if right {
            (r.right(), Align2::RIGHT_CENTER)
        } else {
            (r.left(), Align2::LEFT_CENTER)
        };
        paint::line(
            &p,
            pos2(x, r.center().y),
            align,
            label,
            if hint {
                w::font(13.0 * self.s)
            } else {
                w::font_semibold(16.0 * self.s)
            },
            if hint {
                SpPalette::GREYNEUTRAL_11
            } else {
                SpPalette::FIELD_LABEL
            },
            r.width(),
        );
    }
}

/// Only the measured logical density and physical launcher size are calibrated. The host,
/// language, ownership, cloud capability and accessibility guards are checked by the caller.
pub(super) fn reference_room(width: f32, height: f32, ppp: f32, unit: f32) -> bool {
    ppp.is_finite()
        && ppp > 0.0
        && unit.is_finite()
        && unit > 0.0
        && width.is_finite() && height.is_finite()
        && width >= 760.0*unit && height >= 360.0*unit && width >= height
}

pub(super) fn advanced(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    heading: Rect,
    id: Id,
    expanded: bool,
    s: f32,
) -> bool {
    // A discoverable secondary route, *above* the form. No extra Down stop after Launch options.
    let w = (112.0 * s).min(heading.width() * 0.32);
    let rect = Rect::from_center_size(
        pos2(heading.right() - w * 0.5, heading.center().y),
        vec2(w, (32.0 * s).max(paint::MIN_HIT_TARGET_PX)),
    );
    let h = focus.item(ui, id, rect, clip, Place::Page);
    if h.focused {
        focus.ring_around_clipped(rect, 2.0 * s, clip);
    }
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    paint::line(
        &p,
        rect.right_center() - vec2(5.0 * s, 0.0),
        Align2::RIGHT_CENTER,
        if expanded {
            t!("General")
        } else {
            t!("More options")
        },
        w::font(14.0 * s),
        if h.focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        },
        w - 6.0 * s,
    );
    h.activated
}

// The focus treatment belongs to the compact General form, not to every toggle
// in the application. Rail focus leaves the content controls unaccented.
const FOCUSED_SWITCH_HALO: Color32 = Color32::from_rgb(139, 146, 154);
const IDLE_CHOICE_WELL: Color32 = Color32::from_rgb(68, 70, 77);

fn switch_label_color(focused: bool) -> Color32 {
    if focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    }
}

fn switch_halo(track: Rect, s: f32, focused: bool) -> Option<Rect> {
    focused.then(|| track.expand(3.0 * s))
}

const SELECTED: Color32 = Color32::from_rgb(56, 58, 65);
fn body(ui: &Ui, focus: &mut Focus, id: Id, r: Rect, clip: Rect) -> focus::Hit {
    let hit = focus.item(ui, id, r, clip, Place::Page);
    if hit.focused {
        focus.hide_ring();
    }
    let p = ui.painter().with_clip_rect(clip.intersect(r));
    p.rect_filled(
        r,
        CornerRadius::ZERO,
        if hit.focused {
            SELECTED
        } else {
            SpPalette::GREYNEUTRAL_6
        },
    );
    hit
}

pub(super) fn toggle(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    r: Rect,
    clip: Rect,
    label: &str,
    on: bool,
    s: f32,
) -> bool {
    let hit = body(ui, focus, id, r, clip);
    let p = ui.painter().with_clip_rect(clip.intersect(r));
    let track = Rect::from_center_size(
        pos2(r.right() - 34.0 * s, r.center().y),
        vec2(40.0 * s, 24.0 * s),
    );
    let t = mt38_direct_toggle_phase(
        ui, id.with("sp-toggle"), track, p.clip_rect(), on, false,
    );
    if let Some(halo) = switch_halo(track, s, hit.focused) {
        p.rect_filled(
            halo,
            egui::CornerRadius::same((halo.height() * 0.5).round().clamp(0.0, 255.0) as u8),
            FOCUSED_SWITCH_HALO,
        );
    }
    primitives::sp_toggle(&p, track, on, hit.focused, t, s);
    let x = r.left() + 12.0 * s;
    paint::line(
        &p,
        pos2(x, r.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font(16.0 * s),
        switch_label_color(hit.focused),
        (track.left() - x - 10.0 * s).max(1.0),
    );
    hit.activated
}

pub(super) fn resolution(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    r: Rect,
    clip: Rect,
    (value, hint): (&str, Option<&str>),
    s: f32,
) -> bool {
    let hit = body(ui, focus, id, r, clip);
    let p = ui.painter().with_clip_rect(clip.intersect(r));
    let width = (r.width() * 0.35).min(268.0 * s);
    let well = Rect::from_center_size(
        pos2(r.right() - 12.0 * s - width * 0.5, r.center().y),
        vec2(width, 40.0 * s),
    );
    let color = if hit.focused {
        Color32::BLACK
    } else {
        SpPalette::FIELD_LABEL
    };
    p.rect_filled(
        well,
        CornerRadius::ZERO,
        if hit.focused {
            Color32::WHITE
        } else {
            IDLE_CHOICE_WELL
        },
    );
    let x = r.left() + 12.0 * s;
    let label_w = (well.left() - x - 10.0 * s).max(1.0);
    paint::line(
        &p,
        pos2(x, if hint.is_some() { r.center().y - 10.0 * s } else { r.center().y }),
        Align2::LEFT_CENTER,
        t!("Maximum game resolution"),
        w::font(16.0 * s),
        SpPalette::FIELD_LABEL,
        label_w,
    );
    if let Some(hint) = hint {
        paint::line(
            &p,
            pos2(x, r.center().y + 12.0 * s),
            Align2::LEFT_CENTER,
            hint,
            w::font(12.0 * s),
            SpPalette::GREYNEUTRAL_11,
            label_w,
        );
    }
    paint::line(
        &p,
        well.left_center() + vec2(14.0 * s, 0.0),
        Align2::LEFT_CENTER,
        value,
        w::font(16.0 * s),
        color,
        (width - 48.0 * s).max(1.0),
    );
    let c = well.right_center() - vec2(22.0 * s, 0.0);
    p.add(egui::Shape::convex_polygon(
        vec![
            c + vec2(-6.0 * s, -3.0 * s),
            c + vec2(6.0 * s, -3.0 * s),
            c + vec2(0.0, 4.0 * s),
        ],
        color,
        Stroke::NONE,
    ));
    hit.activated
}

pub(super) fn launch(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    r: Rect,
    clip: Rect,
    value: &str,
    editing: bool,
    s: f32,
) -> bool {
    let hit = focus.item(ui, id, r, clip, Place::Page);
    if hit.focused {
        focus.hide_ring();
    }
    let selected = hit.focused && !editing;
    let p = ui.painter().with_clip_rect(clip.intersect(r));
    p.rect_filled(
        r,
        CornerRadius::ZERO,
        if selected {
            Color32::WHITE
        } else {
            SpPalette::GREYNEUTRAL_6
        },
    );
    if !editing {
        paint::line(
            &p,
            r.left_center() + vec2(16.0 * s, 0.0),
            Align2::LEFT_CENTER,
            value,
            w::font(16.0 * s),
            if selected {
                Color32::BLACK
            } else {
                SpPalette::FIELD_LABEL
            },
            (r.width() - 32.0 * s).max(1.0),
        );
    }
    hit.activated
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap20_rail_to_overlay_focus_changes_ink_and_halo_not_layout() {
        for scale in [0.95, 1.0, 1.9] {
            let switch = Rect::from_center_size(pos2(150.0, 90.0), vec2(40.0, 24.0) * scale);
            assert!(switch_halo(switch, scale, false).is_none());
            let active = switch_halo(switch, scale, true).unwrap();
            assert_eq!(active.center(), switch.center());
            assert!((active.width() - switch.width() - 6.0 * scale).abs() < 0.001);
            assert_eq!(switch_label_color(false), Color32::from_rgb(220, 222, 223));
            assert_eq!(switch_label_color(true), Color32::WHITE);
            assert_ne!(IDLE_CHOICE_WELL, SELECTED);
        }
    }

    #[test]
    fn general_fold_requires_logical_room_not_a_physical_resolution() {
        assert!(reference_room(1920.0, 1080.0, 1.0, 1.9));
        assert!(reference_room(960.0, 540.0, 2.0, 0.95));
        assert!(reference_room(1800.0,1080.0,1.0,1.9));
        assert!(reference_room(1280.0,800.0,1.0,1.3));
        for (w, h, p, u) in [
            (1280.0, 720.0, 1.0, 1.9),
            (1920.0, 1080.0, 1.0, 2.8),
            (1920.0, 1080.0, f32::NAN, 1.9),
            (600.0, 900.0, 1.0, 1.0),
        ] {
            assert!(!reference_room(w, h, p, u));
        }
    }
    #[test]
    fn w194_general_scroll_translates_controls_not_their_gaps() {
        use Band::*;
        let page = Fold {
            left: 504.0,
            top: 76.0,
            width: 1360.0,
            s: 1.9,
        };
        let scrolled = Fold {
            top: page.top - 252.0,
            ..page
        };
        let rows = [Overlay, Resolution, Internal, Cloud, Launch];
        let mut bottom = f32::NEG_INFINITY;
        for band in rows {
            let before = page.rect(band);
            assert!(before.top() >= bottom && before.height() >= 44.0);
            assert_eq!(before.left(), page.left);
            assert_eq!(before.width(), page.width);
            let after = scrolled.rect(band);
            assert!((before.top() - after.top() - 252.0).abs() < 0.01);
            bottom = before.bottom();
        }
        assert!((scrolled.rect(Launch).bottom() - 968.0).abs() < 2.0);
    }
    #[test]
    fn w194_general_six_down_states_reveal_and_settle() {
        use Band::*;
        let fold = Fold {
            left: 510.0,
            top: 0.0,
            width: 1358.0,
            s: 1.9,
        };
        let mut scroll = Scroller::default();
        let mut offsets = Vec::new();
        for b in [Resolution, Internal, Cloud, Launch, Launch, Launch] {
            let r = fold.rect(b);
            scroll.reveal(r.top(), r.bottom(), 928.0, 62.0 * fold.s);
            scroll.clamp(fold.height(), 928.0);
            offsets.push(scroll.target);
        }
        for (actual, expected) in offsets
            .into_iter()
            .zip([0.0, 0.0, 38.0, 252.0, 252.0, 252.0])
        {
            assert!((actual - expected).abs() < 2.0, "{actual} != {expected}");
        }
    }
    #[test]
    fn w194_general_launch_keeps_a_single_clipped_real_click_target() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        let rect = Rect::from_min_size(pos2(180.0, 420.0), vec2(800.0, 76.0));
        let clip = Rect::from_min_max(pos2(180.0, 430.0), pos2(980.0, 491.0));
        let id = Id::unique(("bp-launch-options", 1_u32));
        let at = rect.center();
        let event = |pressed| egui::Event::PointerButton {
            pos: at,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let mut focus = Focus::default();
        for (n, events) in [
            vec![],
            vec![egui::Event::PointerMoved(at), event(true)],
            vec![event(false)],
        ]
        .into_iter()
        .enumerate()
        {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(n as f64 / 60.0),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    assert_eq!(
                        launch(
                            ui,
                            &mut focus,
                            id,
                            rect,
                            clip,
                            "fixture --local",
                            false,
                            1.9
                        ),
                        n == 2
                    );
                    assert_eq!(
                        ui.ctx().read_response(id).unwrap().interact_rect,
                        rect.intersect(clip)
                    );
                },
            );
            output.textures_delta.clear();
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == "fixture --local"))
            );
        }
    }
}
