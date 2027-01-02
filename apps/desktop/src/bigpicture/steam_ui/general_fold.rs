//! General's ordinary Odin presentation. No samples, game IDs, saved values or input scripts.
use super::*;
use super::super::glyphs::{self, GlyphStyle, SteamGlyph};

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

    /// Use only for the Launch bands and their downstream disclosure/extent.
    /// A real retry button can consume more than the passive quota caption.
    pub(super) fn after_quota(self, actual: Rect) -> Self {
        let extra = (actual.bottom() - self.rect(Band::Quota).bottom()).max(0.0);
        Self { top: self.top + extra, ..self }
    }

    /// The title has already been painted. Shift the controls together only
    /// when an actual readout consumes the space above their first row.
    pub(super) fn after_transfer_readout(self, start: f32, end: f32) -> Self {
        let overlay_top = self.rect(Band::Overlay).top();
        if start.is_finite() && end.is_finite() && end > start && end > overlay_top {
            Self { top: self.top + (end - overlay_top), ..self }
        } else {
            self
        }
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

/// Preserve the compact official band for a short readout; let long, passive
/// localized reasons grow before applying the common Launch Options translation.
pub(super) fn quota_passive_row(base: Rect, wrapped_info_h: f32) -> Rect {
    Rect::from_min_max(base.min, pos2(base.right(), quota_enclosing_end(base.top(), wrapped_info_h.max(base.height()))))
}

/// The actual measured retry band, not a passive quota caption.
pub(super) struct QuotaRetryRow {
    pub(super) rect: Rect,
    pub(super) info: Rect,
    pub(super) button: Option<Rect>,
}

// A measured extent must survive translation into the pane's absolute
// coordinates. Rounding the far edge to nearest f32 can make its resulting
// Rect dimension smaller than the measured galley (or minimum hit target).
fn quota_enclosing_end(start: f32, extent: f32) -> f32 {
    let exact = f64::from(start) + f64::from(extent);
    let end = exact as f32;
    if f64::from(end) < exact { end.next_up() } else { end }
}

pub(super) fn quota_retry_row(
    base: Rect, row_h: f32, info_width: f32, wrapped_info_h: f32, label_width: f32, s: f32,
) -> QuotaRetryRow {
    let button_h = row_h.max(paint::MIN_HIT_TARGET_PX).max(base.height());
    let info_h = wrapped_info_h.max(base.height());
    let min = paint::MIN_HIT_TARGET_PX;
    let gap = 6.0 * s;
    let width = base.width();
    let preferred = (102.0 * s).max(label_width + 28.0 * s).max(min);
    let full_info = quota_passive_row(base, wrapped_info_h);
    // The button cannot register an inflated touch region outside its row.
    // A pane narrower than even one minimum target has only passive copy.
    if width < min {
        return QuotaRetryRow { rect: full_info, info: full_info, button: None };
    }
    let button_w = preferred.min(width);
    let button_left = (-quota_enclosing_end(-base.right(), button_w)).max(base.left());
    let info_right = -quota_enclosing_end(-button_left, gap);
    if info_right - base.left() >= info_width {
        let rect = Rect::from_min_max(base.min,
            pos2(base.right(), quota_enclosing_end(base.top(), button_h.max(info_h))));
        let button = Rect::from_min_max(pos2(button_left, rect.top()), rect.max);
        let info = Rect::from_min_max(rect.min, pos2(info_right, rect.bottom()));
        QuotaRetryRow { rect, info, button: Some(button) }
    } else {
        // Keep the same full-size Retry/Confirm target below the text when
        // the two localized labels cannot coexist. The pane owns scrolling.
        let button_top = quota_enclosing_end(full_info.bottom(), gap);
        let button = Rect::from_min_max(pos2(button_left, button_top),
            pos2(base.right(), quota_enclosing_end(button_top, button_h)));
        QuotaRetryRow { rect: full_info.union(button), info: full_info, button: Some(button) }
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

pub(super) fn advanced_rect(heading: Rect, s: f32) -> Rect {
    let width = (112.0 * s).min(heading.width() * 0.32);
    Rect::from_center_size(
        pos2(heading.right() - width * 0.5, heading.center().y),
        vec2(width, heading.height()),
    )
}

pub(super) fn advanced(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    rect: Rect,
    id: Id,
    expanded: bool,
    s: f32,
) -> bool {
    let clip = clip.intersect(ui.clip_rect());
    let whole = complete_row_clip(rect, clip);
    // Keep the full logical row for D-pad and Scroller::reveal, but don't
    // paint, hit-test or activate a fragment at the top/bottom of the pane.
    let h = focus.item(ui, id, rect, if whole { clip } else { Rect::NOTHING }, Place::Page);
    if !whole {
        if h.focused {
            focus.hide_ring();
        }
        return false;
    }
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
        (rect.width() - 10.0 * s).max(1.0),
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

// Cloud's locked copy keeps its original band and endpoint; no widget/
// hit/sound is registered for either the label or the switch.
pub(super) fn cloud_toggle_readonly(
    ui: &Ui, r: Rect, clip: Rect, label: &str, reason: Option<&str>, on: bool, s: f32,
) {
    passive_toggle(ui, r, clip, label, reason, Some(on), s);
}

// An unknown preference has neither knob endpoint.
pub(super) fn passive_toggle(
    ui: &Ui, r: Rect, clip: Rect, label: &str, reason: Option<&str>, on: Option<bool>, s: f32,
) {
    let visible = clip.intersect(r);
    if !visible.is_positive() { return; }
    let p = ui.painter().with_clip_rect(visible);
    p.rect_filled(r, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
    let track = Rect::from_center_size(
        pos2(r.right() - 34.0 * s, r.center().y),
        vec2(40.0 * s, 24.0 * s),
    );
    let mut switch = p.clone();
    switch.multiply_opacity(0.52);
    if let Some(on) = on {
        primitives::sp_toggle(&switch, track, on, false, if on { 1.0 } else { 0.0 }, s);
    } else {
        p.rect_filled(track, primitives::corner_radius(track.height() * 0.5), SpPalette::GREYNEUTRAL_8);
        paint::line(&p, track.center(), Align2::CENTER_CENTER, "?", w::font(13.0 * s),
            SpPalette::FIELD_LABEL, track.width());
    }
    let x = r.left() + 12.0 * s;
    let width = (track.left() - x - 10.0 * s).max(1.0);
    let label_y = r.center().y - if reason.is_some() { 8.0 * s } else { 0.0 };
    paint::line(&p, pos2(x, label_y), Align2::LEFT_CENTER, label,
        w::font(16.0 * s), SpPalette::FIELD_LABEL, width);
    if let Some(reason) = reason {
        paint::line(&p, pos2(x, r.center().y + 10.0 * s), Align2::LEFT_CENTER,
            reason, w::font(12.0 * s), SpPalette::GREYNEUTRAL_11, width);
    }
}

// The field's label, current value and drop arrow all have distinct measured
// lanes. Keep the reference width for short values, but allow longer locale
// strings to take spare row width before wrapping; the whole row still owns input.
struct ResolutionField {
    well: Rect,
    label: Rect,
    value: Rect,
    arrow: Pos2,
    arrow_half: f32,
    galley: std::sync::Arc<egui::Galley>,
}

fn resolution_field(
    p: &egui::Painter, r: Rect, label: &str, hint: Option<&str>, value: &str,
    ink: Color32, s: f32,
) -> ResolutionField {
    let edge = (12.0 * s).min(r.width() * 0.06);
    let gap = (10.0 * s).min(r.width() * 0.05);
    let room = (r.width() - 2.0 * edge - gap).max(1.0);
    let label_need = paint::text_width(p, label, w::font(16.0 * s))
        .max(hint.map_or(0.0, |hint| paint::text_width(p, hint, w::font(12.0 * s))));
    let label_reserve = label_need.max((96.0 * s).min(room * 0.35)).min(room * 0.58);
    let max_well = (room - label_reserve).max(1.0);
    let ordinary = (r.width() * 0.35).min(268.0 * s);
    let unwrapped = p.layout_no_wrap(value.to_owned(), w::font(16.0 * s), ink);
    let natural = unwrapped.size().x + 48.0 * s;
    let width = ordinary.max(natural).min(max_well).max(1.0);
    let pad = (14.0 * s).min(width * 0.12);
    let arrow_slot = (34.0 * s).min(width * 0.30);
    let text_width = (width - pad - arrow_slot).max(1.0);
    let max_well_height = (r.height() - 6.0 * s).max(1.0);
    let text_height = (max_well_height - 8.0 * s).max(1.0);
    let layout = |size| p.layout_job(egui::text::LayoutJob::simple(
        value.to_owned(), w::font(size * s), ink, text_width,
    ));
    // Natural wrapping preserves the entire value. Only if the available
    // height is unusually small, adapt the value font to the measured galley.
    let mut size = 16.0_f32;
    let mut galley = if unwrapped.size().x <= text_width { unwrapped } else { layout(size) };
    for _ in 0..4 {
        let extent = galley.size();
        if extent.x <= text_width && extent.y <= text_height { break; }
        let ratio = (text_width / extent.x.max(1.0))
            .min(text_height / extent.y.max(1.0)).min(0.96);
        let next = (size * ratio).max(10.0);
        if next >= size { break; }
        size = next;
        galley = layout(size);
    }
    let height = (galley.size().y + 8.0 * s).max(40.0 * s).min(max_well_height);
    let well = Rect::from_center_size(
        pos2(r.right() - edge - width * 0.5, r.center().y),
        vec2(width, height),
    );
    let label = Rect::from_min_max(
        pos2(r.left() + edge, r.top()), pos2(well.left() - gap, r.bottom()),
    );
    let value = Rect::from_min_max(
        well.left_top() + vec2(pad, 4.0 * s),
        well.right_bottom() - vec2(arrow_slot, 4.0 * s),
    );
    ResolutionField {
        well, label, value,
        arrow: well.right_center() - vec2((22.0 * s).min(arrow_slot * 0.65), 0.0),
        arrow_half: (6.0 * s).min(arrow_slot * 0.18),
        galley,
    }
}

type ResolutionBadge = (SteamGlyph, SteamGlyphFamily, Vec2);

struct ResolutionPrompt {
    text: String,
    galley: std::sync::Arc<egui::Galley>,
    badge: Option<ResolutionBadge>,
    text_dy: f32,
    size: Vec2,
}

fn resolution_help_glyph(family: SteamGlyphFamily) -> SteamGlyph {
    if family == SteamGlyphFamily::Keyboard {
        SteamGlyph::KeyCap("F4")
    } else {
        SteamGlyph::from_press(Press::Y, family)
    }
}

fn resolution_prompt(
    p: &egui::Painter,
    width: f32,
    status: Option<&str>,
    help: Option<(SteamGlyphFamily, &str)>,
    s: f32,
) -> Option<ResolutionPrompt> {
    let gap = 5.0 * s;
    let badge = help.and_then(|(family, _)| {
        let glyph = resolution_help_glyph(family);
        let h = 17.0 * s;
        let w = glyphs::measure_glyph(p, glyph, family, h, s);
        // Never draw a naked key or hide the status behind a clipped badge.
        (w.is_finite() && w > 0.0 && width >= w + gap + 24.0 * s)
            .then_some((glyph, family, vec2(w, h)))
    });
    let text = if let Some((_, learn)) = help.filter(|_| badge.is_some()) {
        status.map_or_else(|| learn.to_owned(), |status| format!("{learn} · {status}"))
    } else {
        status?.to_owned()
    };
    let inset = badge.map_or(0.0, |(_, _, size)| size.x + gap);
    let mut job = egui::text::LayoutJob::simple(
        text.clone(), w::font(12.0 * s), SpPalette::GREYNEUTRAL_11, (width - inset).max(1.0),
    );
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let text_dy = badge.map_or(0.0, |(_, _, size)| {
        galley.rows.first().map_or(0.0, |row| (size.y - row.rect().height()).max(0.0) * 0.5)
    });
    let text_h = text_dy + galley.size().y;
    let size = vec2(inset + galley.size().x, badge.map_or(text_h, |(_, _, size)| size.y.max(text_h)));
    Some(ResolutionPrompt { text, galley, badge, text_dy, size })
}

fn paint_resolution_prompt(p: &egui::Painter, at: Pos2, prompt: ResolutionPrompt, s: f32) {
    let mut x = at.x;
    if let Some((glyph, family, size)) = prompt.badge {
        let row_h = prompt.galley.rows.first().map_or(size.y, |row| row.rect().height()).max(size.y);
        let rect = Rect::from_center_size(pos2(x + size.x * 0.5, at.y + row_h * 0.5), size);
        glyphs::paint_glyph(p, rect, glyph, family, GlyphStyle::FooterLight, s);
        x += size.x + 5.0 * s;
    }
    paint::line_galley(p, pos2(x, at.y + prompt.text_dy), Align2::LEFT_TOP,
        &prompt.text, prompt.galley, SpPalette::GREYNEUTRAL_11);
}

/// The read-only caption may use full pane width, but never grows the
/// original choice button's hit target or changes its operation.
pub(super) fn resolution_note(
    ui: &Ui, clip: Rect, row: Rect, status: Option<&str>, family: Option<SteamGlyphFamily>, s: f32,
) -> f32 {
    let pad = (12.0 * s).min(row.width() * 0.10);
    let width = (row.width() - 2.0 * pad).max(1.0);
    let help = family.map(|family| (family, t!("Learn more")));
    let Some(prompt) = resolution_prompt(ui.painter(), width, status, help, s) else { return row.bottom() };
    let gap = 4.0 * s + ((paint::MIN_HIT_TARGET_PX - row.height()) * 0.5).max(0.0);
    let bounds = Rect::from_min_size(pos2(row.left() + pad, row.bottom() + gap), vec2(width, prompt.size.y));
    let visible = bounds.intersect(clip).intersect(ui.clip_rect());
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        paint_resolution_prompt(&p, bounds.left_top(), prompt, s);
    }
    bounds.bottom() + 4.0 * s
}

pub(super) fn resolution(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    r: Rect,
    clip: Rect,
    (value, status, family): (&str, Option<&str>, Option<SteamGlyphFamily>),
    s: f32,
) -> (bool, f32) {
    let hit = body(ui, focus, id, r, clip);
    let p = ui.painter().with_clip_rect(clip.intersect(r));
    let color = if hit.focused {
        Color32::BLACK
    } else {
        SpPalette::FIELD_LABEL
    };
    let label = t!("Maximum game resolution");
    let help = family.map(|family| (family, t!("Learn more")));
    let field = resolution_field(&p, r, label, status.or_else(|| help.map(|(_, learn)| learn)), value, color, s);
    let hint_band = Rect::from_min_max(
        pos2(field.label.left(), r.top() + 29.0 * s),
        pos2(field.label.right(), r.bottom() - 3.0 * s),
    );
    let inline = resolution_prompt(&p, hint_band.width(), status, help, s).filter(|prompt| {
        prompt.size.x <= hint_band.width() + 0.5 && prompt.size.y <= hint_band.height()
            && (family.is_none() || prompt.badge.is_some())
    });
    let mut end = r.bottom();
    p.rect_filled(
        field.well,
        CornerRadius::ZERO,
        if hit.focused {
            Color32::WHITE
        } else {
            IDLE_CHOICE_WELL
        },
    );
    let label_p = p.with_clip_rect(p.clip_rect().intersect(field.label));
    let x = field.label.left();
    paint::line(
        &label_p,
        pos2(x, if inline.is_some() { r.top() + 17.0 * s } else { r.center().y }),
        Align2::LEFT_CENTER,
        label,
        w::font(16.0 * s),
        SpPalette::FIELD_LABEL,
        field.label.width(),
    );
    if let Some(prompt) = inline {
        let caption = label_p.with_clip_rect(label_p.clip_rect().intersect(hint_band));
        let y = hint_band.center().y - prompt.size.y * 0.5;
        paint_resolution_prompt(&caption, pos2(x, y), prompt, s);
    } else if status.is_some() || family.is_some() {
        end = resolution_note(ui, clip, r, status, family, s);
    }
    let value_p = p.with_clip_rect(p.clip_rect().intersect(field.value));
    paint::line_galley(
        &value_p, field.value.left_center(), Align2::LEFT_CENTER, value, field.galley, color,
    );
    let c = field.arrow;
    p.add(egui::Shape::convex_polygon(
        vec![
            c + vec2(-field.arrow_half, -3.0 * s),
            c + vec2(field.arrow_half, -3.0 * s),
            c + vec2(0.0, 4.0 * s),
        ],
        color,
        Stroke::NONE,
    ));
    (hit.activated, end)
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
    fn w52_properties_fold_reveals_the_whole_row_before_accepting_input() {
        for s in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 680.0));
            let pane = Rect::from_min_max(pos2(200.0, 40.0), pos2(970.0, 620.0));
            let height = (32.0_f32 * s).max(paint::MIN_HIT_TARGET_PX);
            let heading = Rect::from_min_size(pos2(220.0, pane.bottom() - 7.0), vec2(700.0, height));
            let row = advanced_rect(heading, s);
            let id = Id::new("w52-general-disclosure");
            let scope = Id::new("same-synthetic-properties-visit");
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut draw = |row: Rect, press: bool, events: Vec<egui::Event>| {
                let mut activated = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                    ..Default::default() }, |ui| {
                    focus.current = Some(id);
                    focus.begin(ui, None, press);
                    activated = guarded_complete_property_row(ui, &mut focus, id, row, pane, Some(scope),
                        |ui, focus| advanced(ui, focus, pane, row, id, false, s));
                    assert_eq!(focus.focused(), Some((row, Place::Page)));
                    assert_eq!(ui.ctx().read_response(id).is_some(), pane.contains_rect(row));
                });
                textures.finish(&mut out);
                let painted = out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.job.text == t!("More options")));
                assert_eq!(painted, pane.contains_rect(row));
                activated
            };
            let at = pos2(row.center().x, pane.bottom() - 4.0);
            let pointer = |pressed| egui::Event::PointerButton { pos: at, pressed,
                button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
            assert!(!draw(row, true, vec![]));
            assert!(!draw(row, false, vec![egui::Event::PointerMoved(at), pointer(true)]));
            // Simulate the host settling the reveal for the focused Page row,
            // including the real tail reservation in the compact content.
            let start = row.top() - pane.top();
            scroll.reveal(start, start + row.height(), pane.height(), 62.0 * s);
            scroll.clamp(start + row.height() + 12.0 * s, pane.height());
            let revealed = row.translate(vec2(0.0, -scroll.target));
            assert!(scroll.target > 0.0 && pane.contains_rect(revealed));
            assert!(!draw(revealed, false, vec![pointer(false)]), "never replay the clipped press");
            assert!(!draw(revealed, false, vec![])); // complete, neutral presentation
            assert!(draw(revealed, true, vec![]), "fresh A on the full row");
        }
    }

    #[test]
    fn w52_quota_retry_band_preserves_passive_density_and_reflows_measured_launch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.15, 1.42, 1.5] {
                for width in [900.0, 260.0] {
                    let form = Fold { left: 30.0, top: 0.0, width, s };
                    let base = form.rect(Band::Quota);
                    assert!((base.height() - 22.0 * s).abs() < 0.01);
                    assert_eq!(form.after_quota(base).rect(Band::Launch), form.rect(Band::Launch));
                    let info = "Использовано: 123.45 МБ / Доступно: —";
                    let font = w::font(13.0 * s);
                    let info_width = paint::text_width(ui.painter(), info, font.clone());
                    let wrapped = ui.painter().layout_job(egui::text::LayoutJob::simple(
                        info.into(), font, Color32::WHITE, width,
                    )).size().y + 4.0 * s;
                    let confirm = "Подтвердить";
                    let label_width = paint::text_width(ui.painter(), confirm,
                        w::font_bold(SpTypography::FIELD_LABEL * s));
                    let retry = quota_retry_row(base, 46.0 * s, info_width, wrapped, label_width, s);
                    let button = retry.button.unwrap();
                    assert!(button.width() >= 44.0 && button.height() >= 44.0);
                    assert!(button.width() >= (label_width + 28.0 * s).min(width) - 0.01);
                    assert!(retry.rect.contains_rect(button) && retry.rect.contains_rect(retry.info));
                    assert!(!button.intersects(retry.info));
                    assert_eq!(retry.rect.top(), base.top());
                    assert!(retry.rect.bottom() > base.bottom());
                    if width == 900.0 {
                        assert_eq!(retry.info.top(), button.top());
                    } else {
                        assert!(button.top() > retry.info.bottom(), "localized narrow row should stack");
                        assert!(retry.info.height() >= wrapped);
                    }

                    let launch = form.after_quota(retry.rect);
                    let extra = retry.rect.bottom() - base.bottom();
                    assert!(extra > 0.0);
                    for band in [Band::LaunchTitle, Band::LaunchCopy, Band::Launch] {
                        assert!((launch.rect(band).top() - form.rect(band).top() - extra).abs() < 0.02);
                    }
                    assert!((launch.rect(Band::LaunchTitle).top() - retry.rect.bottom()
                        - (form.rect(Band::LaunchTitle).top() - base.bottom())).abs() < 0.02);
                    let total = form.height() + extra;
                    assert!(total >= launch.rect(Band::Launch).bottom());
                    let mut scroll = Scroller::default();
                    let viewport_h = 320.0;
                    let final_row = launch.rect(Band::Launch);
                    scroll.reveal(final_row.top(), final_row.bottom(), viewport_h, 0.0);
                    scroll.clamp(total, viewport_h);
                    assert!(final_row.top() >= scroll.target - 0.02
                        && final_row.bottom() <= scroll.target + viewport_h + 0.02);
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_quota_retry_measured_extent_survives_scroll_and_fractional_coordinates() {
        // Fractional height at an absolute fold origin can lose a fraction
        // of a point when constructing the far edge with ordinary f32 add.
        for s in [1.0, 1.15, 1.42, 1.5] {
            for top in [-1000.0, -300.0, -50.5, 0.0, 380.25, 800.0] {
                for width in [35.0, 44.0, 260.0, 900.0] {
                    let form = Fold { left: 30.25, top, width, s };
                    let base = form.rect(Band::Quota);
                    let wrapped = 82.31 * s;
                    let retry = quota_retry_row(base, 46.0 * s, 300.0 * s, wrapped, 64.0 * s, s);
                    assert!(retry.info.height() >= wrapped);
                    assert!(retry.rect.contains_rect(retry.info));
                    assert_eq!(retry.rect.top(), base.top());
                    assert_eq!(retry.rect.left(), base.left());
                    assert_eq!(retry.rect.right(), base.right());
                    if width < paint::MIN_HIT_TARGET_PX {
                        assert!(retry.button.is_none());
                        assert_eq!(retry.rect, retry.info);
                    } else {
                        let button = retry.button.expect("room for the real minimum target");
                        assert!(button.width() >= paint::MIN_HIT_TARGET_PX);
                        assert!(button.height() >= paint::MIN_HIT_TARGET_PX);
                        assert!(retry.rect.contains_rect(button) && !button.intersects(retry.info));
                    }
                    let launch = form.after_quota(retry.rect);
                    assert!(launch.rect(Band::LaunchTitle).top() >= retry.rect.bottom());
                    assert!(launch.rect(Band::Launch).bottom() <= launch.top + launch.height());
                }
            }
        }
    }

    #[test]
    fn m12_general_resolution_keeps_full_localized_value_and_one_real_hit() {
        for s in [1.0, 1.25, 1.42, 1.5] {
            for width in [480.0, 760.0] {
                for (label, hint, value) in [
                    ("最大游戏分辨率", "按 Y 或 F4 了解更多", "全局设置（1080×1920）"),
                    ("Maximum game resolution", "Press Y or F4 to learn more", "Use global display setting (12345×67890)"),
                    ("Максимальное разрешение игры", "Узнать больше", "Использовать глобальные настройки дисплея (12345×67890)"),
                ] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let r = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, 65.0) * s);
                    let screen = r.expand(20.0);
                    let id = Id::unique("resolution-fixture");
                    let mut focus = Focus::default();
                    focus.current = Some(id);
                    let at = r.center();
                    let button = |pressed| egui::Event::PointerButton {
                        pos: at, pressed, button: egui::PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    };
                    for (frame, events) in [vec![], vec![egui::Event::PointerMoved(at), button(true)], vec![button(false)]]
                        .into_iter().enumerate()
                    {
                        let mut output = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), time: Some(frame as f64 / 60.0), events,
                            ..Default::default()
                        }, |ui| {
                            let field = resolution_field(ui.painter(), r, label, Some(hint), value, Color32::WHITE, s);
                            assert!(r.contains_rect(field.well) && r.contains_rect(field.label));
                            assert!(field.well.contains_rect(field.value) && field.label.right() < field.well.left());
                            assert!(field.value.right() < field.arrow.x - field.arrow_half);
                            assert!(!field.galley.elided && field.galley.job.text == value);
                            assert!(field.galley.size().x <= field.value.width() + 0.5
                                && field.galley.size().y <= field.value.height() + 0.5, "{value} {s} {width}");
                            focus.begin(ui, None, false);
                            assert_eq!(resolution(ui, &mut focus, id, r, screen, (value, Some(hint), None), s).0, frame == 2);
                            assert_eq!(ui.ctx().read_response(id).unwrap().interact_rect, r);
                        });
                        textures.finish(&mut output);
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                            if t.galley.job.text == value && !t.galley.elided
                                && shape.clip_rect.expand(0.5).contains_rect(t.galley.rect.translate(t.pos.to_vec2())))));
                    }
                }
            }
        }
    }

    #[test]
    fn w52_resolution_prompt_uses_device_badge_and_preserves_wrapped_status() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 630.0));
        let status = "Запрос разрешения игры отклонён. Не удалось подтвердить применение сохранённых настроек разрешения.";
        let mut checked = 0;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0, 1.42, 1.5] {
                for family in [SteamGlyphFamily::Keyboard, SteamGlyphFamily::Xbox, SteamGlyphFamily::Nintendo,
                    SteamGlyphFamily::PlayStation, SteamGlyphFamily::SteamDeck] {
                    let help = Some((family, "Узнать больше"));
                    let width = 182.0 * s;
                    let prompt = resolution_prompt(ui.painter(), width, Some(status), help, s).unwrap();
                    let (glyph, actual_family, glyph_size) = prompt.badge.unwrap();
                    assert_eq!(actual_family, family);
                    assert_eq!(glyph, if family == SteamGlyphFamily::Keyboard { SteamGlyph::KeyCap("F4") } else { SteamGlyph::FaceY });
                    assert!(glyph_size.x > 0.0 && glyph_size.y > 0.0);
                    assert!(!prompt.galley.elided && prompt.galley.rows.len() > 1);
                    assert!(prompt.text.contains(status) && prompt.size.x <= width + 1.0);
                    let passive = resolution_prompt(ui.painter(), width, Some(status), None, s).unwrap();
                    assert!(passive.badge.is_none() && passive.text == status);
                    let narrow = resolution_prompt(ui.painter(), 20.0 * s, Some(status), help, s).unwrap();
                    assert!(narrow.badge.is_none() && narrow.text == status);
                    checked += 1;
                }
            }
        });
        textures.finish(&mut output);
        assert_eq!(checked, 15);
    }

    #[test]
    fn w52_resolution_wrapped_note_keeps_original_choice_hit() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
        let r = Rect::from_min_size(pos2(20.0, 20.0), vec2(250.0, 97.5));
        let id = Id::unique("w52-resolution-help-readout");
        let mut focus = Focus::default();
        let status = "Resolution request was rejected. The display mode is not verified. ".repeat(7);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let (activated, end) = resolution(ui, &mut focus, id, r, screen,
                ("Default", Some(&status), Some(SteamGlyphFamily::Keyboard)), 1.5);
            assert!(!activated && end > r.bottom());
            assert_eq!(ui.ctx().read_response(id).unwrap().interact_rect, r);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w194_general_launch_keeps_a_single_clipped_real_click_target() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
            textures.finish(&mut output);
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == "fixture --local"))
            );
        }
    }

    #[test]
    fn m49c_general_locale_reflow_keeps_all_rows_revealable_and_retires_old_contact() {
        use Band::*;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 400.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let layout = |width: f32, s: f32, caption: &str, action: &str| {
                let form = Fold { left: 29.25, top: 0.0, width, s };
                let base = form.rect(Quota);
                let font = w::font(13.0 * s);
                let info_width = paint::text_width(ui.painter(), caption, font.clone());
                let mut job = egui::text::LayoutJob::simple(caption.into(), font, Color32::WHITE, width);
                job.wrap.break_anywhere = true;
                let wrapped_h = ui.painter().layout_job(job).size().y + 4.0 * s;
                let action_width = paint::text_width(ui.painter(), action, w::font(16.0 * s));
                let quota = quota_retry_row(base, 46.0 * s, info_width, wrapped_h, action_width, s);
                let retry = quota.button.expect("the pane has room for the complete Retry button");
                let launch_form = form.after_quota(quota.rect);
                let launch = launch_form.rect(Launch);
                let heading = Rect::from_min_size(
                    pos2(form.left, launch.bottom() + 10.0 * s),
                    vec2(width, (32.0 * s).max(paint::MIN_HIT_TARGET_PX)),
                );
                let disclosure = advanced_rect(heading, s);
                assert!(quota.rect.contains_rect(retry));
                assert!(!quota.info.intersects(retry));
                assert!(launch_form.rect(LaunchTitle).top() > quota.rect.bottom());
                ([form.rect(Overlay), form.rect(Resolution), form.rect(Internal), form.rect(Cloud),
                    retry, launch, disclosure], heading.bottom() + 12.0 * s)
            };

            let (wide, wide_content) = layout(900.0, 1.0, "Used: 12 MB / Available: —", "Retry");
            let wide_clip = Rect::from_min_size(pos2(29.25, 41.0), vec2(900.0, 280.0));
            let mut scroll = Scroller::default();
            let placement = |row: Rect, clip: Rect, offset: f32| row.translate(vec2(0.0, clip.top() - offset));
            let reveal = |scroll: &mut Scroller, row: Rect, clip: Rect, content: f32| {
                scroll.reveal(row.top(), row.bottom(), clip.height(), 0.0);
                scroll.clamp(content, clip.height());
                placement(row, clip, scroll.target)
            };

            let old_launch = reveal(&mut scroll, wide[5], wide_clip, wide_content);
            assert!(complete_row_clip(old_launch, wide_clip));
            let mut gate = CompleteRowInput::default();
            let visit = Id::unique("same-properties-visit");
            // Mirror the production scope dimensions, retaining the same row ID
            // across mode changes, not the old contact signature.
            let signature = |r: Rect, clip: Rect, compact: bool| complete_row_clip(r, clip).then(|| {
                visit.with(("launch", compact, true))
                    .with((r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()))
            });
            let before = signature(old_launch, wide_clip, true);
            assert!(!gate.observe(before, 7, false, false, false, false));
            assert!(gate.observe(before, 8, true, true, false, false));
            assert!(gate.pointer_press);

            for (caption, action) in [
                ("Espace utilisé : 12 Mo. Impossible de vérifier l’espace disponible pour les sauvegardes.", "Réessayer"),
                ("Использовано: 12 МБ. Не удалось проверить свободное место для сохранений.", "Повторить"),
            ] {
                let mut gate = gate;
                let mut scroll = scroll;
                let caption = caption.repeat(3);
                let (narrow, content) = layout(260.0, 1.5, &caption, action);
                let clip = Rect::from_min_size(pos2(29.25, 41.0), vec2(260.0, 138.0));
                assert!(narrow.windows(2).all(|pair| pair[0].bottom() <= pair[1].top()));
                assert!(!complete_row_clip(placement(narrow[5], clip, scroll.target), clip));
                assert!(!gate.observe(None, 9, true, false, false, false));
                let current = reveal(&mut scroll, narrow[5], clip, content);
                let after = signature(current, clip, false);
                assert!(after.is_some() && after != before);
                assert!(!gate.observe(after, 10, false, false, true, false));
                assert!(!gate.pointer_press, "revealing the reflowed row must not replay the old press");
                assert!(gate.observe(after, 11, false, false, false, false));
                assert!(gate.observe(after, 12, true, true, false, false));
                assert!(gate.observe(after, 13, false, false, true, false) && gate.pointer_press);
                gate.consume(13);
                assert!(!gate.observe(after, 13, false, false, true, false));

                // Move through the actual bands in each direction, all the
                // way from Overlay to the disclosure after the grown Launch.
                for row in narrow.iter().chain(narrow.iter().rev()).copied() {
                    let r = reveal(&mut scroll, row, clip, content);
                    assert!(clip.expand(0.001).contains_rect(r), "{r:?} must be fully revealable in {clip:?}");
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn m49v_reopened_resolution_row_needs_new_contact_before_use_global() {
        use crate::bigpicture::settings::property_input::{PropertyCommit, commit_property_value};
        use std::cell::Cell;

        for s in [1.0, 1.42, 1.5] {
            for label in ["Maximum game resolution", "游戏最大分辨率"] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 500.0));
                let row = Rect::from_min_size(pos2(25.0, 50.0), vec2(560.0, 65.0) * s);
                // Same visual row and geometry, but a different app or visit
                // cannot use its predecessor's unconfirmed input.
                let id = Id::unique("m49v-resolution-row");
                let a = id.with((42u32, 1u64));
                let b = id.with((43u32, 2u64));
                let reopened = id.with((43u32, 3u64));
                let at = row.center();
                let button = |pressed| egui::Event::PointerButton {
                    pos: at,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                };
                let app_a = Some("1280x720");
                let app_b = Cell::new(Some("1600x900"));
                let global = "1920x1080";
                let writes = Cell::new(0);
                let mut gate = CompleteRowInput::default();
                let frames = [
                    (Some(a), vec![], false),
                    (Some(a), vec![egui::Event::PointerMoved(at), button(true)], false),
                    (Some(b), vec![button(false)], false),
                    (Some(b), vec![], false),
                    (Some(b), vec![button(true)], false),
                    (None, vec![button(false)], false), // host has retired the visit
                    (Some(reopened), vec![], false),
                    (Some(reopened), vec![button(true)], false),
                    (Some(reopened), vec![button(false)], true),
                    (Some(reopened), vec![], false),
                ];
                for (index, (scope, events, accepted)) in frames.into_iter().enumerate() {
                    let mut actual = false;
                    let mut layout_ok = false;
                    let expected_value = if scope == Some(a) { app_a } else { app_b.get() };
                    let label_value = expected_value.unwrap_or(global);
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events,
                        time: Some(index as f64 / 60.0), ..Default::default()
                    }, |ui| {
                        let frame = ui.ctx().cumulative_frame_nr();
                        let (down, press, release) = ui.input(|i| (
                            i.pointer.primary_down(), i.pointer.primary_pressed(),
                            i.pointer.primary_released()));
                        let signature = scope.filter(|_| complete_row_clip(row, screen));
                        let ready = gate.observe(signature, frame, down, press, release, false);
                        actual = ready && release && gate.pointer_press;
                        if release { gate.consume(frame); }
                        let painter = ui.painter();
                        let field = resolution_field(
                            painter, row, label, None, label_value, Color32::WHITE, s);
                        layout_ok = !field.galley.elided && field.galley.job.text == label_value
                            && row.contains_rect(field.well) && field.label.right() < field.well.left();
                    });
                    textures.finish(&mut output);
                    assert!(layout_ok, "current resolution value must fit before confirmation");
                    assert_eq!(actual, accepted, "wrong contact authorized at frame {index}");
                    if actual {
                        // The fixture is in memory; the same real CAS helper as
                        // the resolution writer must reject the first app's value.
                        assert_eq!(commit_property_value(&app_a, Some(app_b.get()), None,
                            |_| -> Result<Option<Option<&str>>, ()> {
                                panic!("a previous game's readback must not write")
                            }), PropertyCommit::Stale);
                        let shown = app_b.get();
                        assert_eq!(commit_property_value(&shown, Some(app_b.get()), None, |next| {
                            writes.set(writes.get() + 1);
                            app_b.set(*next);
                            Ok::<_, ()>(Some(app_b.get()))
                        }), PropertyCommit::Verified);
                    }
                    assert_eq!(writes.get(), usize::from(index >= 8));
                }
                assert_eq!(app_b.get(), None);
                assert_eq!(app_a, Some("1280x720"));
                assert_eq!(global, "1920x1080");
            }
        }
    }

    // The quota read and the save-copy status are independent: no quota,
    // pending, a stacked retry, and a verified quota may each take a different
    // height while the surrounding controls keep their own coordinate space.
    #[test]
    fn m54y_cloud_fold_keeps_readout_growth_below_the_cloud_switch() {
        use super::super::{properties_cloud_status_band, properties_quota_caption_galley};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (width, s) in [(320.0, 1.0), (360.0, 1.42), (480.0, 1.5)] {
                let form = Fold { left: 30.25, top: -37.125, width, s };
                let base = form.rect(Band::Quota);
                let cloud = form.rect(Band::Cloud);
                let current_launch = form.rect(Band::Launch);
                let font = w::font(13.0 * s);
                let measure = |label: &str, wrap: f32| {
                    let job = egui::text::LayoutJob::simple(
                        label.into(), font.clone(), Color32::WHITE, wrap,
                    );
                    properties_quota_caption_galley(ui.painter(), job, wrap, wrap.is_finite()).size()
                };
                let capacity = "Espace utilisé : 123 456,78 Mo / Capacité disponible : 999 999,99 Mo";
                let busy = "Synchronisation Steam Cloud demandée. Vérification de la copie sélectionnée en cours.";
                let error = "Impossible de vérifier la capacité. La copie sélectionnée reste non confirmée.";
                let passive = |r: Rect, label| {
                    quota_passive_row(r, measure(label, width).y + 4.0 * s)
                };
                let full = |label| measure(label, f32::INFINITY).x;
                let retry = quota_retry_row(
                    base, 46.0 * s, full(error), measure(error, width).y + 4.0 * s,
                    full("Confirmer la lecture"), s,
                );
                let button = retry.button.expect("enough room for Retry/Confirm");
                assert!(retry.rect.contains_rect(button) && !retry.info.intersects(button));
                assert!(button.top() > retry.info.bottom(), "long retry must stack");

                // Replay Idle → Pending → Retry → Idle and require the two
                // Idle geometries to match, not accumulate historical heights.
                let idle = Some(passive(base, capacity));
                let mut first_idle = None;
                for (stage, quota, summary) in [
                    (0, idle, "Synchronisation terminée"),
                    (1, None, busy),
                    (2, Some(passive(base, "Lecture de la capacité en cours…")), busy),
                    (3, Some(retry.rect), error),
                    (4, idle, "Synchronisation terminée"),
                ] {
                    let status = properties_cloud_status_band(
                        base, quota, measure(summary, width).y + 4.0 * s, s,
                    );
                    if let Some(quota) = quota {
                        assert!(quota.top() > cloud.bottom() && quota.bottom() < status.top());
                    }
                    let lower = form.after_quota(status);
                    assert!(lower.rect(Band::LaunchTitle).top() > status.bottom());
                    let launch = lower.rect(Band::Launch);
                    let heading = Rect::from_min_size(
                        pos2(form.left, launch.bottom() + 10.0 * s),
                        vec2(width, (32.0 * s).max(paint::MIN_HIT_TARGET_PX)),
                    );
                    let disclosure = advanced_rect(heading, s);
                    assert!(heading.contains_rect(disclosure) && !launch.intersects(disclosure));
                    let viewport_h = 155.0;
                    let extent = heading.bottom() + 12.0 * s - form.top;
                    let overflow = (extent - viewport_h).max(0.0);
                    let bottom_view = Rect::from_min_size(
                        pos2(form.left, form.top + overflow),
                        vec2(width, viewport_h),
                    );
                    assert!(bottom_view.contains_rect(launch) && bottom_view.contains_rect(disclosure));
                    if stage == 0 {
                        first_idle = Some((launch, disclosure));
                    } else if stage == 3 {
                        assert!(launch.top() > first_idle.unwrap().0.top());
                        assert!(launch.top() > current_launch.top());
                    } else if stage == 4 {
                        assert_eq!(Some((launch, disclosure)), first_idle);
                    }
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    // A quota observation may change without moving either target (for example,
    // two failures with equivalent wording). The old contact still belongs to
    // the old observation, while a fresh contact can use the new paint.
    #[test]
    fn m57q_long_quota_reflow_tracks_real_launch_and_retry_hit_targets() {
        use super::super::{
            guarded_complete_property_row, paint_properties_cloud_caption,
            paint_properties_quota_retry, properties_cloud_status_band,
            properties_quota_caption_galley, properties_quota_layout_key,
        };
        use client::cloud::{PropertiesQuotaOutcome, PropertiesQuotaReadStatus};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 1200.0));
        let visit = Id::unique("m57q-synthetic-properties");
        let launch_id = visit.with("launch");
        let retry_id = visit.with("retry");
        let caption = "La capacité disponible pour les sauvegardes de ce jeu ne peut pas être vérifiée pour le moment. L’espace affiché ne confirme pas que la copie choisie est synchronisée.";
        let retry_label = "Confirmer la lecture";
        let launch_preview = "fixture --local";
        let mut original_launch = None;
        let mut retry_layout: Option<(Rect, Rect)> = None;

        // 0=no quota, 1=pending, 2=retryable failure, 3=another retryable
        // failure with identical dimensions. Keep the exact same stable IDs.
        for (frame, (stage, contact, clipped, expect_launch, expect_retry)) in [
            (0, 0, false, false, false),
            (1, 0, false, false, false),
            (2, 0, false, false, false),
            (2, 1, false, false, false), // down on the original Launch
            (3, 2, false, false, false), // same rect, retired observation
            (3, 0, false, false, false),
            (3, 3, false, false, false), // a fresh Retry succeeds
            (3, 4, false, false, true),
            (3, 0, false, false, false),
            (3, 1, false, false, false),
            (3, 2, false, true, false), // fresh Launch on the shifted row
            (3, 1, false, false, false),
            (3, 2, true, false, false), // still under the pointer, now clipped
            (0, 0, false, false, false), // disappearing quota restores origin
        ]
        .into_iter()
        .enumerate()
        {
            let mut events = Vec::new();
            if contact != 0 {
                let (edit, retry) = retry_layout.unwrap();
                let pos = if contact <= 2 { edit.center() } else { retry.center() };
                if contact % 2 == 1 {
                    events.push(egui::Event::PointerMoved(pos));
                }
                events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: contact % 2 == 1,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut expected = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(frame as f64 / 60.0),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    let form = Fold { left: 29.25, top: -37.125, width: 286.0, s: 1.5 };
                    let base = form.rect(Band::Quota);
                    let status = match stage {
                        0 => None,
                        1 => Some(PropertiesQuotaReadStatus::Pending),
                        _ => Some(PropertiesQuotaReadStatus::Finished(if stage == 2 {
                            PropertiesQuotaOutcome::TimedOut
                        } else {
                            PropertiesQuotaOutcome::ServerUnavailable
                        })),
                    };
                    let copy = if stage == 1 { "Lecture de la capacité en cours…" } else { caption };
                    let job = |text: &str| egui::text::LayoutJob::simple(
                        text.into(), w::font(13.0 * form.s), Color32::WHITE, f32::INFINITY,
                    );
                    let measure = |text, width, wrap| {
                        properties_quota_caption_galley(ui.painter(), job(text), width, wrap).size()
                    };
                    let mut retry = None;
                    let quota = status.map(|st| {
                        let wrapped = measure(copy, base.width(), true);
                        let height = wrapped.y + 4.0 * form.s;
                        if st.can_retry() {
                            let label_width = paint::text_width(
                                ui.painter(), retry_label,
                                w::font_bold(SpTypography::FIELD_LABEL * form.s),
                            );
                            let row = quota_retry_row(
                                base, 46.0 * form.s, measure(copy, f32::INFINITY, false).x,
                                height, label_width, form.s,
                            );
                            let button = row.button.expect("Retry remains reachable");
                            assert!(wrapped.y > base.height(), "translation must really wrap");
                            assert!(button.top() > row.info.bottom() && row.rect.contains_rect(button));
                            retry = Some(button);
                            (row.rect, row.info)
                        } else {
                            let rect = quota_passive_row(base, height);
                            (rect, rect)
                        }
                    });
                    let status_copy = "État de la copie sélectionnée";
                    let status_rect = properties_cloud_status_band(
                        base, quota.map(|row| row.0), measure(status_copy, base.width(), true).y + 4.0 * form.s,
                        form.s,
                    );
                    let lower = form.after_quota(status_rect);
                    let edit = lower.rect(Band::Launch);
                    assert!(status_rect.bottom() < lower.rect(Band::LaunchTitle).top());
                    assert!((edit.top() - form.rect(Band::Launch).top()
                        - (status_rect.bottom() - base.bottom()).max(0.0)).abs() < 0.001);
                    if frame == 0 {
                        original_launch = Some(edit);
                    } else if stage == 0 {
                        assert_eq!(Some(edit), original_launch);
                    } else {
                        assert!(edit.top() > original_launch.unwrap().top());
                    }
                    let clip = if clipped {
                        Rect::from_min_max(screen.min, pos2(screen.right(), edit.bottom() - 5.0))
                    } else {
                        screen
                    };
                    if let Some((_, info)) = quota {
                        paint_properties_cloud_caption(ui, info, clip, job(copy), true);
                    }
                    paint_properties_cloud_caption(ui, status_rect, clip, job(status_copy), true);
                    let scope = properties_quota_layout_key(visit, status);
                    let retried = retry.is_some_and(|button| {
                        if let Some(previous) = retry_layout {
                            assert_eq!(previous, (edit, button), "the two retry layouts must be identical");
                        }
                        retry_layout = Some((edit, button));
                        paint_properties_quota_retry(ui, &mut focus, retry_id, button, clip,
                            scope.with(false), retry_label, form.s)
                    });
                    let launched = guarded_complete_property_row(
                        ui, &mut focus, launch_id, edit, clip, Some(scope.with(("launch", true, true))),
                        |ui, focus| launch(ui, focus, launch_id, edit, clip, launch_preview, false, form.s),
                    );
                    expected = Some((launched, retried, edit, retry, clip, quota.map(|r| r.1)));
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            let (launched, retried, edit, retry, clip, info) = expected.unwrap();
            assert_eq!((launched, retried), (expect_launch, expect_retry), "frame {frame}");
            let hit = |id| crate::test_textures::last_pass_widget(&ctx, id)
                .expect("painted input must register a target").interact_rect;
            assert_eq!(hit(launch_id), edit.intersect(clip));
            if let Some(button) = retry {
                assert_eq!(hit(retry_id), button);
            } else {
                assert!(crate::test_textures::last_pass_widget(&ctx, retry_id).is_none());
            }
            if stage >= 2 {
                let galley = output.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.job.text == caption => Some((entry.clip_rect, text)),
                    _ => None,
                }).expect("full translated quota description must paint");
                assert_eq!(Some(galley.0), info);
                assert!(!galley.1.galley.elided && galley.1.galley.rows.len() > 1);
                let ink = Rect::from_min_size(galley.1.pos, galley.1.galley.size());
                assert!(galley.0.expand(0.001).contains_rect(ink));
            }
        }
    }

    #[test]
    fn m54y_cloud_fold_remeasures_long_language_and_reveals_picker_ends() {
        use super::super::{PropertyLanguageAccess, properties_cloud_status_band, sized_properties_language_band};
        use super::super::super::gap5_geometry as picker;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let french = "Chinois traditionnel (Hong Kong) / Mise à jour nécessaire / Langue installée : Portugais (Brésil)";
            let reason = "Vérification de la copie sélectionnée en cours. Cet état ne confirme pas la synchronisation.";
            for (w,s) in [(300.0, 1.0), (360.0, 1.42), (460.0, 1.5)] {
                let form = Fold { left: 30.0, top: -37.0, width: w, s };
                let (short, short_lower)=sized_properties_language_band(form, PropertyLanguageAccess::Select, painter, "Français", None);
                let (long, long_lower)=sized_properties_language_band(form, PropertyLanguageAccess::Select, painter, french, None);
                let (blocked, blocked_lower)=sized_properties_language_band(form, PropertyLanguageAccess::ReadOnly, painter, french, Some(reason));
                let (short,long,blocked)=(short.unwrap(),long.unwrap(),blocked.unwrap());
                assert!(long.height() > short.height() && blocked.height() > long.height(), "{w} {s}: language text must truly reflow");
                for (r, low) in [(short,short_lower), (long,long_lower), (blocked,blocked_lower)] {
                    assert_eq!(r.top(),short.top());
                    assert!(form.rect(Band::Overlay).bottom() < r.top());
                    assert!(r.bottom() < low.rect(Band::ResolutionTitle).top());
                    assert!(r.bottom() < low.rect(Band::Cloud).top());
                    let base = low.rect(Band::Quota);
                    let reason_h = painter.layout(reason.into(),w::font(13.0*s),Color32::WHITE,w).size().y + 4.0*s;
                    let quota = quota_passive_row(base, reason_h);
                    let status = properties_cloud_status_band(base, Some(quota), reason_h,s);
                    assert!(low.rect(Band::Cloud).bottom() < quota.top() && quota.bottom() < status.top());
                    assert!(low.after_quota(status).rect(Band::LaunchTitle).top() > status.bottom());
                }

                // Vary real row heights and row counts while the live field is
                // open. Scroll to both ends and remeasure the closed field.
                for options in [vec!["Français","Cancel"],vec!["Français",french,"Español de Latinoamérica","Português (Brasil)","Cancel"]] {
                    let mut y=0.0;
                    let viewport=155.0;
                    let bands:Vec<_>=options.iter().enumerate().map(|(i,label)| {
                        let a=y;
                        let h=painter.layout((*label).into(),w::font(18.0*s),Color32::WHITE,w-52.0).size().y;
                        y+=picker::picker_row_height(picker::Menu::Language.height(i,options.len())*s,h,6.0,44.0,viewport);
                        (a,y)
                    }).collect();
                    let last=bands.len()-1;
                    let (a,b)=bands[last];
                    let end=picker::scroll(None,last,a,b,viewport,y,0.0);
                    assert!(a>=end-0.001 && b<=end+viewport+0.001);
                    let start=picker::scroll(Some((last,end)),0,bands[0].0,bands[0].1,viewport,y,0.0);
                    assert_eq!(start,0.0);
                }
                let (again, after)=sized_properties_language_band(form,PropertyLanguageAccess::Select,painter,french,None);
                assert_eq!(again.unwrap(),long);
                assert_eq!(after.rect(Band::Cloud),long_lower.rect(Band::Cloud));
            }
        });
        crate::test_textures::finish_frame(&ctx,&mut output);
    }
}
