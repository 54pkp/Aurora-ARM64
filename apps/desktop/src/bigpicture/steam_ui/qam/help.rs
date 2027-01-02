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

const SAVE_CLIP_CHORD: &str = "help-chord-3";
const SAVE_CLIP_UNAVAILABLE: &str = "help-save-clip-unavailable";

fn guide_row_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

#[derive(Clone, Copy)]
pub(crate) struct HelpModel {
    pub family: GlyphFamily,
    pub swap_ab: bool,
    /// ARM Linux's physical Guide+South override from the current Pad handler.
    pub physical_south_quick_access: bool,
    /// The page host supplies these from the actual route and runtime state.
    pub keyboard: bool,
    pub screenshot: bool,
    /// Current game and grant, not merely a detected export tool.
    pub save_clip: bool,
    pub brightness: bool,
    pub magnifier: bool,
    /// Routing hint for the long hold that opens the force-quit confirmation.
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

impl HelpModel {
    // Family identifies the physical labels; swap_ab selects which physical
    // position the input router treats as Confirm. A Nintendo East is A.
    pub(crate) fn face_roles(&self) -> (paint::FaceAction, paint::FaceAction) {
        if self.swap_ab {
            (paint::FaceAction::Back, paint::FaceAction::Confirm)
        } else {
            (paint::FaceAction::Confirm, paint::FaceAction::Back)
        }
    }
    pub(crate) fn can_review_force_quit(&self) -> bool {
        // On ARM64 swapped Cancel is the physical South consumed by QAM.
        self.open_game_menu && !(self.swap_ab && self.physical_south_quick_access)
    }
}

fn rows(model: &HelpModel) -> [Row; 7] {
    let (confirm, back) = model.face_roles();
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
            key: SAVE_CLIP_CHORD,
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
            // Guide+Back does not open the ordinary menu or quit immediately.
            // Keep the already localized name used by the global chord sheet.
            label: t!("Force quit current game"),
            enabled: model.can_review_force_quit(),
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

fn help_label(p: &egui::Painter, label: &str, width: f32, scale: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(), w::font(SpTypography::FIELD_LABEL * scale),
        SpPalette::HIGH_EMPHASIS, width.max(1.0),
    );
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

// Long read-only text is part of the scroll content, not an activation
// target. Give each bounded group of measured lines its own D-pad reveal
// anchor. The actual action remains a separate, fully visible button.
pub(crate) fn text_reveal_pages(galley: &egui::Galley, viewport_h: f32) -> Vec<(usize, f32, f32)> {
    if !viewport_h.is_finite() || viewport_h <= 0.0 {
        return Vec::new();
    }
    let mut pages = Vec::new();
    let mut page: Option<(usize, f32, f32)> = None;
    for (index, row) in galley.rows.iter().enumerate() {
        let rect = row.rect();
        if !rect.is_finite() || rect.height() <= 0.0 {
            continue;
        }
        match page {
            Some((start, top, bottom)) if rect.bottom() - top > viewport_h => {
                pages.push((start, top, bottom));
                page = Some((index, rect.top(), rect.bottom()));
            }
            Some((start, top, _)) => page = Some((start, top, rect.bottom())),
            None => page = Some((index, rect.top(), rect.bottom())),
        }
    }
    if let Some(page) = page {
        pages.push(page);
    }
    pages
}

pub(crate) fn draw_report_body(rows: &mut super::DrawerRows<'_>, text: &str) {
    let width = rows.span.span();
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let ink = rows.theme.text;
    let painter = rows.ui.painter().with_clip_rect(clip);
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(), w::font(17.5 * rows.s), ink, width,
    );
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    let galley = painter.layout_job(job);
    let origin = pos2(rows.span.min, rows.y) - galley.rect.min.to_vec2();
    // Keep the reveal anchor shorter than the viewport so an adjacent
    // direction or manual scroll can always expose the next group.
    for (start, top, bottom) in text_reveal_pages(&galley, (clip.height() * 0.7).max(1.0)) {
        let rect = Rect::from_min_max(
            pos2(rows.span.min, origin.y + top),
            pos2(rows.span.max, origin.y + bottom),
        );
        let hit = rows.focus.item(
            rows.ui, guide_row_id("help-report-body").with(start), rect, Rect::NOTHING, rows.place,
        );
        if hit.focused && clip.intersects(rect) {
            rows.focus.hide_ring();
            painter.rect_filled(rect.intersect(clip), CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
        }
    }
    rows.y += galley.size().y + 20.0 * rows.s;
    painter.galley(origin, galley, ink);
}

#[derive(Clone, Copy)]
pub(crate) struct ActionStyle {
    pub min_height: f32,
    pub gap: f32,
    pub font: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub radius: f32,
    pub emphasize_focus: bool,
}

/// One measured scroll row, one stable focus ID, one activation target.
/// A clipped row remains in D-pad order so the drawer can reveal it, but
/// even Focus's one-shot A cannot navigate until the whole button is shown.
pub(crate) fn draw_action(
    rows: &mut super::DrawerRows<'_>,
    id: Id,
    title: &str,
    enabled: bool,
    style: ActionStyle,
) -> (bool, bool) {
    let width = rows.span.span();
    if !width.is_finite() || width <= 0.0 {
        return (false, false);
    }
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let pad_x = style.pad_x.min(width * 0.25);
    let label_width = (width - 2.0 * pad_x).max(1.0);

    let high_contrast = style.emphasize_focus
        && rows.ui.ctx().data(|d| {
            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
                .unwrap_or(false)
        });
    let normal_ink = if enabled {
        SpPalette::FIELD_LABEL
    } else {
        rows.theme.text_faint
    };
    let measure = |medium, ink, size| {
        let font = if medium {
            w::font_medium(size)
        } else {
            w::font(size)
        };
        let mut job =
            egui::text::LayoutJob::simple(title.to_owned(), font, ink, label_width);
        job.halign = egui::Align::Center;
        job.wrap.break_anywhere = true;
        job.wrap.max_rows = usize::MAX;
        job.wrap.overflow_character = None;
        rows.ui.painter().layout_job(job)
    };
    // High zoom can put the preferred row height above the entire viewport.
    // Fit the full label and both weights to the viewport, not the changing
    // visible slice of a row. Keep the touch floor and leave room for the
    // scroller to reveal the whole rect despite subpixel rounding.
    let fit_height = (clip.is_finite() && clip.is_positive()
        && clip.height() >= paint::MIN_HIT_TARGET_PX)
        .then(|| (clip.height() - 2.0).max(paint::MIN_HIT_TARGET_PX));
    let min_height = fit_height.map_or(style.min_height, |height| style.min_height.min(height));
    let layout = |size| {
        let normal = measure(high_contrast, normal_ink, size);
        let focused = enabled.then(|| measure(style.emphasize_focus, SpPalette::FOCUS_INK, size));
        let h = normal.size().y.max(focused.as_ref().map_or(0.0, |g| g.size().y));
        (normal, focused, min_height.max(h + 2.0 * style.pad_y))
    };
    let mut labels = layout(style.font);
    if let Some(height) = fit_height && labels.2 > height {
        for ratio in [0.9, 0.8, 0.7, 0.6, 0.5] {
            let size = (style.font * ratio).max(14.0).min(style.font);
            labels = layout(size);
            if labels.2 <= height || size <= 14.0 {
                break;
            }
        }
        if labels.2 > height {
            let text_h = labels
                .0
                .size()
                .y
                .max(labels.1.as_ref().map_or(0.0, |g| g.size().y));
            let tight_pad_y = style.pad_y.min(((height - text_h) * 0.5).max(0.0));
            labels.2 = min_height.max(text_h + 2.0 * tight_pad_y);
        }
    }
    let (normal_label, focused_label, height) = labels;
    let rect = Rect::from_min_max(
        pos2(rows.span.min, rows.y),
        pos2(rows.span.max, rows.y + height),
    );
    rows.y = rect.bottom() + style.gap;

    // A fully laid out rectangle is not a report presentation receipt if
    // this pass is disabled, invisible, sizing-only or about to be discarded.
    let full = enabled
        && rows.ui.is_enabled()
        && rows.ui.is_visible()
        && !rows.ui.is_sizing_pass()
        && !rows.ui.ctx().will_discard()
        && rect.is_finite()
        && clip.is_positive()
        && clip.contains_rect(rect);
    let can_activate = rows.active && full;
    let previous_focus = (rows.focus.current, rows.focus.by_pointer);
    let hit = enabled.then(|| {
        rows.focus.item(
            rows.ui,
            id,
            rect,
            if can_activate { clip } else { Rect::NOTHING },
            rows.place,
        )
    });
    let response = hit.as_ref().and_then(|hit| hit.response.as_ref());
    let clicked = response.is_some_and(|r| r.clicked());
    let primary = response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let down = response.is_some_and(|r| r.is_pointer_button_down_on());
    // The same help row ID is used through accessibility/viewport reflow.
    // Egui's click alone can be a release on the old overlapping rectangle.
    // Share the existing visible press-path-release witness, and explicitly
    // retire it on inactive/hidden/disabled passes. D-pad reveal stays local.
    let pointer_id = rows.ui.id().with(("qam-help-action", id));
    let (pointer_ok, _) = primitives::visible_selection_pointer(
        rows.ui, pointer_id, rect, clip, can_activate, primary, down,
    );
    let accepted = can_activate && hit.as_ref().is_some_and(|hit| hit.activated)
        && (!clicked || pointer_ok);
    let rejected_click = clicked && !accepted;
    let focused = if rejected_click {
        // Focus::item clears by_pointer on any click, even if the row
        // was already focused. A stale release must not change either
        // the logical row or its input modality and trigger pad scrolling.
        rows.focus.current = previous_focus.0;
        rows.focus.by_pointer = previous_focus.1;
        rows.ui.ctx().request_repaint();
        previous_focus.0 == Some(id)
    } else {
        hit.as_ref().is_some_and(|hit| hit.focused)
    };
    if focused {
        rows.focus.hide_ring();
    }
    let visible = clip.intersect(rect);
    if visible.is_positive() {
        let painter = rows.ui.painter().with_clip_rect(visible);
        let (bg, ink, text) = if focused {
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                focused_label.unwrap_or(normal_label),
            )
        } else {
            (egui::Color32::from_rgb(50, 55, 61), normal_ink, normal_label)
        };
        painter.rect_filled(rect, paint::radius(style.radius), bg);
        let text_top_left = rect.center() - text.size() * 0.5;
        painter.galley(text_top_left - text.rect.min.to_vec2(), text, ink);
    }
    (accepted, full)
}

fn covered_stop_review_caption(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::SimplifiedChinese => "先关闭快捷访问，再长按打开停止游戏确认。",
        i18n::Lang::French => "Fermez l’accès rapide, puis maintenez ces touches pour ouvrir la confirmation d’arrêt.",
        i18n::Lang::Spanish => "Cierra el acceso rápido y mantén pulsados estos botones para abrir la confirmación de cierre.",
        i18n::Lang::Russian => "Закройте быстрый доступ, затем удерживайте эти кнопки, чтобы открыть подтверждение остановки игры.",
        i18n::Lang::English => "Close Quick Access, then hold these buttons to open the game stop review.",
    }
}

// A wrapped shortcut that fits is one reading stop. Only truly taller
// labels need overlapping page context for the next directional press.
fn keyboard_reveal_pages(label: &egui::Galley, height: f32) -> Vec<(usize, f32, f32)> {
    let budget = if label.size().y <= height { height } else { height * 0.7 };
    text_reveal_pages(label, budget)
}

/// Draw-time navigation only: a tall controller caption needs more than one
/// reading stop, just like a tall keyboard caption. The first stop keeps the
/// historical chord ID; subsequent stops never register actionable geometry.
#[allow(clippy::too_many_arguments)]
fn register_chord_caption_stops(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    rect: Rect,
    clip: Rect,
    place: Place,
    label: &egui::Galley,
    origin_y: f32,
    continuations: &mut Vec<(Id, Id)>,
) -> bool {
    let (first, extra) = chord_caption_stop_geometry(rect, clip.height(), label, origin_y);
    let mut focused = focus.item(ui, id, first, Rect::NOTHING, place).focused;
    for (start, anchor) in extra {
        let part = id.with(("help-caption-part", start));
        continuations.push((part, id));
        focused |= focus.item(ui, part, anchor, Rect::NOTHING, place).focused;
    }
    focused
}

fn chord_caption_stop_geometry(
    rect: Rect,
    height: f32,
    label: &egui::Galley,
    origin_y: f32,
) -> (Rect, Vec<(usize, Rect)>) {
    if !height.is_finite() || height <= 0.0 || rect.height() <= height {
        return (rect, Vec::new());
    }
    let budget = (height * 0.7).max(1.0).min(height);
    let first = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + budget));
    let extra = text_reveal_pages(label, budget).into_iter().filter_map(|(start, top, bottom)| {
        let bottom = (origin_y + bottom).min(rect.bottom());
        if bottom <= first.bottom() {
            return None;
        }
        // The page budget groups complete lines. A single taller line may
        // still fit the actual viewport: keep its start in the reveal anchor.
        let top = (origin_y + top).max(rect.top()).max(bottom - height);
        (bottom > top).then(|| {
            (start, Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom)))
        })
    }).collect();
    (first, extra)
}

fn retire_help_read_stop(ui: &Ui, focus: &mut Focus, next: Id) {
    // A currently focused reading stop can disappear while covered. Its
    // confirm edge or held pointer must not be transferred to the real Back
    // control (or to a different destination) when the page is shown again.
    focus.take_press();
    focus.retire_drawer_pointer_for_repaint();
    focus.redirect_direction(next);
    ui.ctx().request_repaint();
}

fn keyboard_help_lines() -> impl Iterator<Item = (&'static str, String)> {
    use super::super::super::input::{self, Press};
    input::key_map(false)
        .into_iter()
        .filter_map(|(key, action)| match (key, action) {
            (egui::Key::F2, Press::QuickAccess) => {
                Some(("help-key-quick-access", format!("F2 · {}", t!("Quick Access"))))
            }
            (egui::Key::Escape, Press::B) => Some(("help-key-back", format!("Esc · {}", t!("Back")))),
            _ => None,
        })
}

#[derive(Clone, Copy)]
enum HelpReadStop {
    Keyboard(Id),
    Chord(Id),
}

impl HelpReadStop {
    fn keyboard_redirect(
        self, keyboard: bool, old: Id, exists: impl Fn(Id) -> bool,
    ) -> Option<Id> {
        let Self::Keyboard(first) = self else { return None; };
        if !keyboard {
            // A mapped keyboard hint has no equivalent controller chord.
            return Some(guide_row_id("help-detail-back"));
        }
        // Reflow removed the continuation. Keep its mapped key, not the
        // different row that happens to lie nearest the old geometry.
        (!exists(old) && exists(first)).then_some(first)
    }
}

/// Content-only renderer. Returns the end of its viewport content, never an
/// action; button/pointer presses on these rows have no command consumer.
#[cfg(test)]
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
    draw_help_sheet(ui, focus, clip, span, start_y, scale, active, place, model, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_qam_help(
    ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, start_y: f32, scale: f32,
    active: bool, place: Place, model: &HelpModel, reviewable_after_close: bool,
) -> f32 {
    draw_help_sheet(ui, focus, clip, span, start_y, scale, active, place, model,
        Some(reviewable_after_close))
}

#[allow(clippy::too_many_arguments)]
fn draw_help_sheet(
    ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, start_y: f32, scale: f32,
    active: bool, place: Place, model: &HelpModel, reviewable_after_close: Option<bool>,
) -> f32 {
    if !span.min.is_finite() || !span.max.is_finite() || span.max <= span.min {
        return start_y;
    }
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
    let width = end_x - span.min;
    let pad = (10.0 * s).min(width * 0.08);
    let inner_w = (width - 2.0 * pad).max(1.0);
    let active = active && ui.is_enabled() && ui.is_visible() && !ui.is_sizing_pass()
        && !ui.ctx().will_discard() && clip.is_positive();
    let stop_key = ui.id().with("qam-help-caption-stops").with(ui.ctx().viewport_id());
    let original_focus = focus.current;
    let previous_stop = if active {
        ui.ctx().data(|d| {
            d.get_temp::<Vec<(Id, HelpReadStop)>>(stop_key)
                .and_then(|old| old.into_iter().find(|(part, _)| Some(*part) == original_focus))
                .map(|(_, row)| row)
        })
    } else {
        None
    };
    let continued_chord = match previous_stop {
        Some(HelpReadStop::Chord(row)) => Some(row),
        _ => None,
    };
    let focused_chord = continued_chord.or(original_focus);
    let back = guide_row_id("help-detail-back");
    if model.family == GlyphFamily::Keyboard {
        if active && focused_chord.is_some_and(|id| {
            id == guide_row_id(SAVE_CLIP_UNAVAILABLE)
                || rows(model).iter().any(|row| id == guide_row_id(row.key))
        }) {
            retire_help_read_stop(ui, focus, back);
        }
        let mut stops = Vec::new();
        // The real mapper owns the labels, and the real Back is still the
        // only button. Register measured text independently of paint clipping
        // so keyboard Up/Down can reveal it without granting Select.
        for (key, line) in keyboard_help_lines() {
            let label = help_label(&body, &line, inner_w, s);
            let rect = Rect::from_min_size(pos2(span.min, y), vec2(width, label.size().y + 10.0 * s));
            let origin = pos2(span.min + pad, y + 5.0 * s) - label.rect.min.to_vec2();
            let pages = keyboard_reveal_pages(&label, clip.height());
            let first = pages.first().map(|&(start, _, _)| guide_row_id(key).with(start));
            for (start, top, bottom) in pages {
                let id = guide_row_id(key).with(start);
                if let Some(first) = first {
                    stops.push((id, HelpReadStop::Keyboard(first)));
                }
                let anchor = Rect::from_min_max(
                    pos2(span.min, origin.y + top),
                    pos2(end_x, origin.y + bottom),
                );
                if active && focus.current == Some(id) {
                    focus.take_press();
                }
                if focus.item(ui, id, anchor, Rect::NOTHING, place).focused {
                    focus.hide_ring();
                    let highlight = anchor.intersect(clip);
                    if highlight.is_positive() {
                        body.rect_filled(highlight, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
                    }
                }
            }
            let visible = rect.intersect(clip);
            if visible.is_positive() {
                body.with_clip_rect(visible).galley(origin, label, SpPalette::HIGH_EMPHASIS);
            }
            y = rect.bottom();
        }
        if active {
            if focus.current == original_focus
                && let Some((stop, old)) = previous_stop.zip(original_focus)
                && let Some(next) = stop.keyboard_redirect(true, old, |id| focus.exists(id))
            {
                retire_help_read_stop(ui, focus, next);
            }
            ui.ctx().data_mut(|d| d.insert_temp(stop_key, stops));
        }
        return y;
    }
    if let Some((stop, old)) = previous_stop.zip(original_focus)
        && let Some(next) = stop.keyboard_redirect(false, old, |_| false)
    {
        // Do not transfer the retired hint's confirm or touch to Back.
        retire_help_read_stop(ui, focus, next);
    }
    let mut continuations = Vec::new();
    let chord = guide_row_id(SAVE_CLIP_CHORD);
    let unavailable = guide_row_id(SAVE_CLIP_UNAVAILABLE);
    if active {
        // The reason and chord describe the same logical position in the list.
        // Keep controller scroll there if the real recording witness changes.
        let (retired, next) = if model.save_clip {
            (unavailable, chord)
        } else {
            (chord, unavailable)
        };
        if focused_chord == Some(retired) {
            retire_help_read_stop(ui, focus, next);
        }
    }

    let mut current_rows = rows(model);
    if let Some(available_after_close) = reviewable_after_close {
        let stop = &mut current_rows[6];
        stop.enabled &= available_after_close;
        stop.label = covered_stop_review_caption(i18n::language());
    }
    if active && current_rows.iter().any(|row| {
        !row.enabled && row.key != SAVE_CLIP_CHORD && focused_chord == Some(guide_row_id(row.key))
    }) {
        // A layout collision or lost page capability can also retire a
        // focused continuation. Restore the real Back control, not an orphan.
        retire_help_read_stop(ui, focus, guide_row_id("help-detail-back"));
    }
    for row in current_rows {
        if !row.enabled {
            if row.key == SAVE_CLIP_CHORD {
                // This is a read-only status, not a disabled or pretend button.
                // Give it its own controller scroll anchor so the short reason
                // can be revealed when high scale pushes it below the fold.
                let caption = super::super::super::save30_unavailable_caption();
                let label = help_label(&body, &caption, inner_w, s);
                let rect = Rect::from_min_size(
                    pos2(span.min, y),
                    vec2(width, label.size().y + 12.0 * s),
                );
                let origin = pos2(rect.left() + pad, rect.top() + 6.0 * s)
                    - label.rect.min.to_vec2();
                let focused = register_chord_caption_stops(
                    ui, focus, unavailable, rect, clip, place, &label, origin.y, &mut continuations,
                );
                if focused {
                    focus.hide_ring();
                }
                y = rect.bottom();
                let visible = rect.intersect(clip);
                if visible.is_positive() {
                    let p = body.with_clip_rect(visible);
                    let ink = if focused {
                        p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
                        SpPalette::HIGH_EMPHASIS
                    } else {
                        SpPalette::LABEL_SUBTEXT
                    };
                    p.galley(origin, label, ink);
                }
            }
            continue;
        }
        let glyph_s = s.min(inner_w / 140.0);
        let badge_h = 23.0 * glyph_s;
        let guide_w = guide_width(&body, model.family, badge_h, glyph_s);
        let glyph_w = glyphs::measure_glyph(&body, row.glyph, model.family, badge_h, glyph_s);
        let chord_w = guide_w + 16.0 * glyph_s + glyph_w
            + if row.glyph == SteamGlyph::LStick { 10.0 * glyph_s } else { 0.0 };
        let hold = row.hold_ms.map(|ms| body.layout_no_wrap(
            format!("{ms} ms"), w::font(10.0 * glyph_s), SpPalette::LABEL_SUBTEXT,
        ));
        let group_w = chord_w.max(hold.as_ref().map_or(0.0, |g| g.size().x));
        let group_h = badge_h + hold.as_ref().map_or(0.0, |g| 3.0 * glyph_s + g.size().y);
        let inline_w = inner_w - group_w - pad;
        // Budget an actual text column, or put the complete caption underneath.
        // Measure the same galley we paint: no guessed height or two-line cutoff.
        let inline = help_label(&body, row.label, inline_w.max(1.0), s);
        let (stacked, label) = if inline_w < 88.0 * s || inline.size().y > group_h + 5.0 * s {
            let wide = help_label(&body, row.label, inner_w, s);
            if inline_w < 88.0 * s || group_h + 5.0 * s + wide.size().y < inline.size().y {
                (true, wide)
            } else { (false, inline) }
        } else { (false, inline) };
        let content_h = if stacked { group_h + 5.0*s + label.size().y }
            else { group_h.max(label.size().y) };
        let row_h = paint::row_height(52.0, s).max(content_h + 12.0*s);
        let rect = Rect::from_min_max(pos2(span.min, y), pos2(end_x, y + row_h));
        // Keep D-pad registration/scroll but do not create an egui click
        // response. A pointer click on an instruction must not give a Confirm
        // cue or publish a footer Select for a non-action.
        let content_top = rect.center().y - 0.5 * content_h;
        let group_y = if stacked { content_top } else { rect.center().y - group_h * 0.5 };
        let label_at = if stacked {
            pos2(rect.left() + pad, group_y + group_h + 5.0 * s)
        } else {
            pos2(rect.left() + pad + group_w + pad, rect.center().y - label.size().y * 0.5)
        };
        let focused = register_chord_caption_stops(
            ui, focus, guide_row_id(row.key), rect, clip, place, &label, label_at.y,
            &mut continuations,
        );
        if focused {
            focus.hide_ring();
        }
        y = rect.bottom();
        // These rows are read-only. Keep the visible slice readable while scrolling.
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        let p = body.with_clip_rect(visible);
        if focused {
            p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
        }
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        let sep_y = ((rect.bottom() * ppp - 0.55).floor() + 0.5) / ppp;
        let divider = Stroke::new(1.0 / ppp, SpPalette::FIELD_SEPARATOR);
        p.line_segment(
            [pos2(rect.left(), sep_y), pos2(rect.right(), sep_y)],
            divider,
        );

        let group_x = rect.left() + pad;
        let mut x = group_x + (group_w - chord_w) * 0.5;
        let badge_y = group_y + badge_h * 0.5;
        let guide =
            Rect::from_center_size(pos2(x + guide_w * 0.5, badge_y), vec2(guide_w, badge_h));
        paint_guide(&p, guide, model.family, glyph_s);
        x = guide.right() + 8.0 * glyph_s;
        let plus_center = Pos2::new(x, badge_y);
        let plus_stroke = Stroke::new(glyph_s.max(1.0), SpPalette::FIELD_LABEL);
        for arm in [vec2(3.0 * glyph_s, 0.0), vec2(0.0, 3.0 * glyph_s)] {
            p.line_segment([plus_center - arm, plus_center + arm], plus_stroke);
        }
        x += 8.0 * glyph_s;
        let key = Rect::from_center_size(pos2(x + glyph_w * 0.5, badge_y), vec2(glyph_w, badge_h));
        glyphs::paint_glyph(&p, key, row.glyph, model.family, GlyphStyle::FooterLight, glyph_s);
        if row.glyph == SteamGlyph::LStick {
            chevrons(&p, key.right() + 5.0 * glyph_s, badge_y, glyph_s);
        }
        if let Some(hold) = hold {
            p.galley(pos2(group_x + (group_w - hold.size().x) * 0.5, key.bottom() + 3.0 * glyph_s),
                hold, SpPalette::LABEL_SUBTEXT);
        }
        let label_clip = Rect::from_min_max(label_at, pos2(rect.right() - pad, rect.bottom()))
            .intersect(visible);
        if label_clip.is_positive() {
            p.with_clip_rect(label_clip).galley(label_at, label, SpPalette::HIGH_EMPHASIS);
        }
    }
    if active {
        if let Some(row) = continued_chord
            && focus.current == original_focus
            && original_focus.is_some_and(|id| !focus.exists(id))
            && focus.exists(row)
        {
            // Reflow can make the extra reading stop unnecessary; keep the
            // logical chord, not an old coordinate or disabled input target.
            retire_help_read_stop(ui, focus, row);
        }
        let stops = continuations.into_iter()
            .map(|(part, row)| (part, HelpReadStop::Chord(row)))
            .collect::<Vec<_>>();
        ui.ctx().data_mut(|d| d.insert_temp(stop_key, stops));
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Shape;

    #[test]
    fn m46l_short_help_view_reveals_the_whole_last_controller_caption_line() {
        use super::super::super::super::focus::Scroller;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let s = 2.84; // 142% picture, 200% text in the ordinary Help drawer.
            let caption = covered_stop_review_caption(i18n::Lang::French);
            let label = help_label(ui.painter(), caption, 118.0, s);
            assert!(label.rows.len() > 2, "fixture must wrap the last chord caption");
            let line = label.rows.last().unwrap().rect();
            let height = line.height() + 3.0;
            assert!(line.height() > height * 0.7 && line.height() < height);
            let label_y = 300.0;
            let row = Rect::from_min_max(pos2(0.0, 220.0),
                pos2(140.0, label_y + label.size().y + 6.0 * s));
            let (_, pages) = chord_caption_stop_geometry(row, height, &label, label_y);
            let (index, tail) = *pages.last().expect("last chord has a read stop");
            assert_eq!(index, label.rows.len() - 1);
            assert!(tail.height() <= height);
            let mut scroll = Scroller::default();
            scroll.reveal(tail.top(), tail.bottom(), height, 28.0 * s);
            scroll.clamp(row.bottom(), height);
            let displayed = line.translate(vec2(0.0, label_y - scroll.target));
            assert!(
                displayed.top() >= -0.001 && displayed.bottom() <= height + 0.001,
                "last caption line {displayed:?} is clipped in 0..{height}, tail {tail:?}"
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn wrapped_keyboard_hint_is_one_stop_until_it_exceeds_the_viewport() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let hint = help_label(ui.painter(), "F2 · Acceso\nrápido", 340.0, 2.13);
            assert_eq!(hint.rows.len(), 2);
            let height = hint.size().y;
            let pages = keyboard_reveal_pages(&hint, height + 1.0);
            assert_eq!(pages, vec![(0, hint.rows[0].rect().top(), hint.rows[1].rect().bottom())]);
            let split = keyboard_reveal_pages(&hint, height - 1.0);
            assert_eq!(split.len(), 2);
            assert_eq!((split[0].0, split[1].0), (0, 1));
            assert!(keyboard_reveal_pages(&hint, 0.0).is_empty());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_m43p_keyboard_read_stop_redirect_tracks_the_real_wrapped_pages() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut measured = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let layout = |size, width| ui.painter().layout(
                "F2 — Quick Access".into(), egui::FontId::proportional(size),
                egui::Color32::WHITE, width,
            );
            let narrow = layout(32.0, 80.0);
            let wide = layout(16.0, 280.0);
            measured = Some((keyboard_reveal_pages(&narrow, 55.0),
                keyboard_reveal_pages(&wide, 200.0)));
        });
        textures.finish(&mut out);
        let (narrow, wide) = measured.expect("measured the caption");
        assert!(narrow.len() > 1);
        assert_eq!(wide.len(), 1);
        let row = guide_row_id("help-key-quick-access");
        let first = row.with(wide[0].0);
        let old = row.with(narrow[1].0);
        let stop = HelpReadStop::Keyboard(first);
        assert_ne!(old, first);
        assert_eq!(stop.keyboard_redirect(true, old, |id| id == old || id == first), None);
        assert_eq!(stop.keyboard_redirect(true, old, |id| id == first), Some(first));
        assert_eq!(stop.keyboard_redirect(true, old, |_| false), None);
        assert_eq!(stop.keyboard_redirect(false, old, |_| false),
            Some(guide_row_id("help-detail-back")));
        assert_eq!(HelpReadStop::Chord(first).keyboard_redirect(false, old, |_| false), None);
    }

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
    fn w52_report_body_reveal_pages_cover_long_fixture_at_normal_and_large_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let fixture = format!("{}\n{}", "synthetic/fixture/".repeat(48), "\u{4e2d}\u{6587}\u{6545}\u{969c}".repeat(60));
        for (width, height, scale) in [(300.0, 240.0, 1.0), (240.0, 170.0, 1.5), (185.0, 170.0, 2.25)] {
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            // Even an accidental A on a read-only anchor cannot activate
            // the next action. The production body registers no click rect.
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
                let mut job = egui::text::LayoutJob::simple(fixture.clone(), w::font(17.5*scale),
                    theme.text, width);
                job.wrap.break_anywhere = true;
                job.wrap.max_rows = usize::MAX;
                job.wrap.overflow_character = None;
                let galley = ui.painter().layout_job(job);
                let pages = text_reveal_pages(&galley, height * 0.7);
                assert!(pages.len() > 1 && !galley.elided);
                assert_eq!(pages.first().unwrap().1, galley.rows.first().unwrap().rect().top());
                assert_eq!(pages.last().unwrap().2, galley.rows.last().unwrap().rect().bottom());
                for row in &galley.rows {
                    let rect = row.rect();
                    assert!(pages.iter().any(|(_, top, bottom)| rect.top() >= *top && rect.bottom() <= *bottom));
                }
                let body = guide_row_id("help-report-body").with(pages[0].0);
                focus.current = Some(body);
                focus.begin(ui, None, true);
                let mut rows = super::super::DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: bounds, span: bounds.x_range(),
                    y: 0.0, s: scale, active: true, place: Place::Page, open_style: true,
                };
                draw_report_body(&mut rows, &fixture);
                assert!(rows.y > height);
                let next = guide_row_id("help-detail-back");
                let (accepted, full) = draw_action(&mut rows, next, t!("Back"), true, ActionStyle {
                    min_height: 44.0, gap: 12.0, font: 16.0*scale,
                    pad_x: 6.0, pad_y: 6.0, radius: 2.0, emphasize_focus: false,
                });
                assert!(!accepted && !full);
                assert_eq!(rows.focus.current, Some(body));
            });
            textures.finish(&mut out);
            assert!(!out.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))));
        }
    }

    #[test]
    fn m57g_long_report_body_scroll_retires_old_back_contact_at_large_scale() {
        use egui::{Event, Modifiers, PointerButton};
        let text = format!("Échec\n{}\n{}\n{}", "ошибка/".repeat(48),
            "重试".repeat(128), "x".repeat(400));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(570.0, 420.0));
        let back = guide_row_id("help-detail-back");
        for (width, scale) in [(238.0, 1.0), (192.0, 1.5), (169.0, 2.25)] {
            let theme = ui::Theme::daylight();
            let clip = Rect::from_min_size(pos2(50.0, 40.0), vec2(width, 238.0));
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let style = ActionStyle { min_height: 44.0 * scale, gap: 12.0,
                font: 17.0 * scale, pad_x: 7.0, pad_y: 4.0, radius: 2.0, emphasize_focus: false };
            let mut tick = 0;
            let mut frame = |scroll: f32, events: Vec<Event>| {
                tick += 1;
                let mut outcome = (false, false);
                let mut actual = Rect::NOTHING;
                let mut output = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(f64::from(tick) / 10.0),
                    events, ..Default::default()
                }, |ui| {
                    let mut panel = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                    panel.set_clip_rect(clip);
                    focus.begin(&panel, None, false);
                    let mut rows = super::super::DrawerRows {
                        ui: &panel, theme: &theme, focus: &mut focus, y: clip.top() - scroll,
                        s: scale, clip, span: clip.x_range(), active: true, place: Place::Page,
                        open_style: true,
                    };
                    draw_report_body(&mut rows, &text);
                    let top = rows.y;
                    outcome = draw_action(&mut rows, back, "Retour", true, style);
                    actual = Rect::from_min_max(pos2(clip.left(), top),
                        pos2(clip.right(), rows.y - style.gap));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let body = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(body) if body.galley.job.text == text => Some(body),
                    _ => None,
                });
                let body_complete = body.is_some_and(|body| !body.galley.elided
                    && body.galley.rows.len() > 4
                    && body.galley.rows.iter().all(|row| row.rect().width() <= width + 1.0));
                assert!(output.platform_output.commands.is_empty());
                (outcome, actual, body_complete)
            };
            let (first, below, complete) = frame(0.0, vec![]);
            assert_eq!(first, (false, false));
            assert!(complete, "the long multilingual issue is not elided");
            let scroll = below.center().y - clip.center().y;
            let (shown, rect, complete) = frame(scroll, vec![]);
            assert_eq!(shown, (false, true));
            assert!(complete && clip.contains_rect(rect));
            let point = rect.center();
            let touch = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            assert_eq!(frame(scroll, vec![Event::PointerMoved(point), touch(true)]).0, (false, true));
            let (stale, relocated, _) = frame(scroll + 8.0, vec![touch(false)]);
            assert!(relocated.contains(point) && relocated != rect);
            assert_eq!(stale, (false, true), "a drag/reflow while reading cannot leave this draft");
            assert_eq!(frame(scroll + 8.0, vec![touch(true)]).0, (false, true));
            assert_eq!(frame(scroll + 8.0, vec![touch(false)]).0, (true, true));
        }
    }

    #[test]
    fn w51_help_report_action_fits_a_short_view_without_slice_reflow() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(185.0, 170.0));
        let theme = ui::Theme::daylight();
        let id = Id::unique("report-action");
        let mut focus = Focus::default();
        for title in ["Review your report before submitting", "送信する前にレポートを確認する", "提交前请先检查反馈内容"] {
            let mut first = None;
            for y in [0.0, 140.0] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    focus.current = Some(id);
                    focus.begin(ui, None, false);
                    let mut rows = super::super::DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: view, span: view.x_range(),
                        y, s: 2.25, active: true, place: Place::Page, open_style: true,
                    };
                    let style = ActionStyle { min_height: 90.0, gap: 20.0, font: 36.0, pad_x: 15.0,
                        pad_y: 10.0, radius: 2.0, emphasize_focus: true };
                    let (activated, full) = draw_action(&mut rows, id, title, true, style);
                    assert!(!activated);
                    assert_eq!(full, y == 0.0);
                    let height = rows.y - y - style.gap;
                    assert!(height >= style.min_height && height <= view.height());
                    assert!((height - *first.get_or_insert(height)).abs() < 0.001);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w52_qam_help_reveals_and_activates_above_the_touch_floor() {
        use super::super::super::super::focus::Scroller;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let clip = Rect::from_min_size(pos2(400.0, 70.0), vec2(185.0, 72.0));
        let id = Id::unique("short-help-action");
        let theme = ui::Theme::daylight();
        let title = "Consulter le site d'assistance";
        let style = ActionStyle {
            min_height: 90.0, gap: 20.0, font: 36.0, pad_x: 15.0,
            pad_y: 10.0, radius: 2.0, emphasize_focus: true,
        };
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut frame = |bounds: Rect, top: f32, press: bool, events: Vec<egui::Event>| {
            let mut activation = (false, false);
            let mut row = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, press);
                    let mut rows = super::super::DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: bounds,
                        span: bounds.x_range(), y: top, s: 2.25, active: true,
                        place: Place::Page, open_style: true,
                    };
                    activation = draw_action(&mut rows, id, title, true, style);
                    row = rows.focus.focused().unwrap().0;
                    rows.focus.end(&[id], id);
                },
            );
            textures.finish(&mut out);
            (activation, row)
        };

        let top = clip.top() + 120.0;
        let (hidden, row) = frame(clip, top, true, Vec::new());
        assert_eq!(hidden, (false, false));
        assert!(row.height() >= paint::MIN_HIT_TARGET_PX && row.height() < style.min_height);

        // Use the same reveal coordinates as the QAM host, then press fresh.
        let mut scroll = Scroller::default();
        scroll.reveal(row.top() - clip.top(), row.bottom() - clip.top(), clip.height(), 42.0);
        let y = top - scroll.target;
        let (pad, visible) = frame(clip, y, true, Vec::new());
        assert_eq!(pad, (true, true));
        assert!(clip.contains_rect(visible));
        assert!((row.height() - visible.height()).abs() < 0.001);

        let at = visible.center();
        let edge = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(clip, y, false, vec![egui::Event::PointerMoved(at), edge(true)]).0,
            (false, true));
        assert_eq!(frame(clip, y, false, vec![edge(false)]).0, (true, true));

        let below_floor = Rect::from_min_size(clip.min, vec2(clip.width(), 38.0));
        let (inert, row) = frame(below_floor, below_floor.top(), true, Vec::new());
        assert_eq!(inert, (false, false));
        assert!(row.height() >= paint::MIN_HIT_TARGET_PX);
    }

    #[test]
    fn w52_help_pointer_release_requires_same_full_actual_row_and_visible_pass() {
        let theme = ui::Theme::daylight();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 520.0));
        let clip = Rect::from_min_size(pos2(300.0, 40.0), vec2(300.0, 420.0));
        let id = Id::unique("help-reflow");
        let back = Id::unique("help-other");
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            focus.current = Some(id);
            let style = ActionStyle { min_height: 48.0 * s, gap: 12.0 * s, font: 18.0 * s,
                pad_x: 12.0 * s, pad_y: 6.0 * s, radius: 2.0, emphasize_focus: true };
            let mut frame = |focus: &mut Focus, top: f32, enabled: bool, preferred: Option<Id>,
                         press: bool, events: Vec<egui::Event>| {
                if preferred.is_some() { focus.current = preferred; focus.by_pointer = false; }
                let mut result = (false, false);
                let mut rect = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events,
                    ..Default::default() }, |ui| {
                    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                    body.set_clip_rect(clip);
                    if !enabled { body.disable(); }
                    focus.begin(&body, None, press);
                    let mut rows = super::super::DrawerRows {
                        ui: &body, theme: &theme, focus: &mut *focus, clip, span: clip.x_range(),
                        y: clip.top(), s, active: true, place: Place::Page, open_style: true,
                    };
                    let _ = draw_action(&mut rows, back, "Back", true, style);
                    rows.y = top;
                    result = draw_action(&mut rows, id, "Review the report before submitting", true, style);
                    rect = Rect::from_min_max(pos2(clip.left(), top),
                        pos2(clip.right(), rows.y - style.gap));
                });
                textures.finish(&mut out);
                (result, rect)
            };
            let y = clip.top() + 100.0;
            let (initial, first) = frame(&mut focus, y, true, None, false, vec![]);
            assert_eq!(initial, (false, true));
            let p = first.center();
            let edge = |pressed| egui::Event::PointerButton {
                pos: p, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(&mut focus, y, true, None, false,
                vec![egui::Event::PointerMoved(p), edge(true)]).0, (false, true));
            let (retired, shifted) = frame(&mut focus, y + 12.0, true, Some(back), false, vec![edge(false)]);
            assert!(first.contains(p) && shifted.contains(p), "overlapping but relocated button");
            assert_ne!(first, shifted);
            assert_eq!(retired, (false, true), "old release cannot advance the report");
            assert_eq!(focus.current, Some(back), "old release cannot steal focus");
            assert_eq!(frame(&mut focus, y + 12.0, true, None, false, vec![edge(true)]).0, (false, true));
            assert_eq!(frame(&mut focus, y + 12.0, true, None, false, vec![edge(false)]).0, (true, true));
            assert_eq!(
                frame(&mut focus, y + 12.0, true, None, false, vec![edge(true)]).0,
                (false, true)
            );
            // The same ID was previously focused by pointer. The rejected
            // overlapping release must not make it a controller focus.
            focus.by_pointer = true;
            assert_eq!(
                frame(&mut focus, y, true, None, false, vec![edge(false)]).0,
                (false, true)
            );
            assert_eq!(focus.current, Some(id));
            assert!(focus.by_pointer, "stale release must preserve pointer focus");
            let (inactive, _) = frame(&mut focus, y + 12.0, false, Some(id), true, vec![]);
            assert_eq!(inactive, (false, false), "disabled paint is not report review evidence");
            assert_eq!(frame(&mut focus, y + 12.0, true, Some(id), true, vec![]).0, (true, true));
        }
    }

    #[test]
    fn wave25_help_bilingual_labels_wrap_entire_text_at_narrow_and_wide_widths() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.5] {
                for width in [86.0, 132.5, 165.0, 340.0] {
                    for text in ["Open the in-game menu using the controller shortcut",
                        "按住控制器快捷键打开游戏内菜单并返回焦点",
                        "打开游戏内快速访问菜单后长按控制器快捷键切换显示模式并返回上一页"] {
                        let g = help_label(ui.painter(), text, width, s);
                        assert_eq!(g.text(), text);
                        assert!(!g.elided && g.size().x <= width + 1.0);
                        assert!(g.size().y > 0.0);
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_help_long_action_reveals_without_entering_native_footer_at_100_and_150() {
        let screen = Rect::from_min_size(pos2(13.0, 19.0), vec2(1920.0, 1080.0));
        // Synthetic extended copy stands in for a long localized label.
        let title = "Review this synthetic report only after reading the full description and the "
            .to_owned() + "steps to reproduce the issue. Then select the review action a second time.";

        for percent in [100_u8, 150] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let (layout, s) = super::super::rail::compute_calibrated_qam_layout(
                screen, 1.42, 1.0, percent, false, 1.0, true,
            );
            let view = layout.viewport;
            let footer_top = layout.panel_rect.bottom();
            assert!(view.is_positive() && view.bottom() <= footer_top);
            assert!(footer_top < screen.bottom());

            let span = Rangef::new(view.left() + 10.0 * s, view.right() - 10.0 * s);
            let style = ActionStyle {
                min_height: paint::row_height(40.0, s),
                gap: 20.0 * s,
                font: 16.0 * s,
                pad_x: 10.0 * s,
                pad_y: 5.0 * s,
                radius: 2.0 * s,
                emphasize_focus: false,
            };
            let theme = ui::Theme::daylight();
            let id = Id::unique(("w52-long-help-action", percent));
            let mut frame = |top: f32, press: bool| {
                let mut action = (false, false);
                let mut height = 0.0;
                let mut focus = Focus::default();
                focus.current = Some(id);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(view).id_salt("test-help-body"));
                    body.set_clip_rect(view);
                    focus.begin(&body, None, press);
                    let mut rows = super::super::DrawerRows {
                        ui: &body, theme: &theme, focus: &mut focus, clip: view, span,
                        y: top, s, active: true, place: Place::Page, open_style: true,
                    };
                    action = draw_action(&mut rows, id, &title, true, style);
                    height = rows.y - top - style.gap;
                    rows.focus.end(&[id], id);
                });
                textures.finish(&mut out);
                let mut label_painted = false;
                for shape in &out.shapes {
                    if let Shape::Text(text) = &shape.shape
                        && text.galley.text() == title.as_str()
                    {
                        label_painted = true;
                        assert!(!text.galley.elided);
                        assert!(text.galley.rows.len() > 1, "long label actually wrapped");
                        assert!(shape.clip_rect.bottom() <= footer_top);
                    }
                }
                (action, height, label_painted)
            };

            let (idle, height, label_painted) = frame(view.top() + 2.0, false);
            assert_eq!(idle, (false, true));
            assert!(label_painted && height <= view.height());
            let (clipped, clipped_height, _) = frame(view.bottom() - height * 0.5, true);
            assert_eq!(clipped, (false, false), "old A cannot activate below the body edge");
            assert!((height - clipped_height).abs() < 0.001);
            let (revealed, _, label_painted) = frame(view.bottom() - height - 2.0, true);
            assert_eq!(revealed, (true, true));
            assert!(label_painted);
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
        assert_eq!(actual[6].label, t!("Force quit current game"));
        assert_eq!(actual[6].hold_ms, Some(DEFAULT_FORCE_CLOSE_HOLD_MS));

        m.swap_ab = true;
        assert_eq!(rows(&m)[0].glyph, SteamGlyph::FaceBack);
        assert_eq!(rows(&m)[6].glyph, SteamGlyph::FaceConfirm);
        m.family = GlyphFamily::Nintendo;
        // Swapped Nintendo: the recognizer sees East (physical A) for quick
        // access and South (physical B) for force-quit unless South is taken.
        assert_eq!(rows(&m)[0].glyph, SteamGlyph::FaceBack);
        assert_eq!(rows(&m)[6].glyph, SteamGlyph::FaceConfirm);

        m.physical_south_quick_access = true;
        assert!(!rows(&m)[6].enabled);
        m.swap_ab = false;
        assert!(rows(&m)[6].enabled);
    }

    #[test]
    fn m22_help_disconnect_retires_only_shortcut_focus_to_its_back_row() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = full();
        model.family = GlyphFamily::Keyboard;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0));
        let span = Rangef::new(0.0, 600.0);
        for old in [id(0), id(6), guide_row_id(SAVE_CLIP_UNAVAILABLE), Id::unique("elsewhere")] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut focus = Focus::default();
                focus.current = Some(old);
                assert!(draw_help(ui, &mut focus, screen, span, 7.0, 1.0, true, Place::Page, &model) > 7.0);
                let back = guide_row_id("help-detail-back");
                assert_eq!(focus.current, Some(if old == Id::unique("elsewhere") { old } else { back }));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w44_help_guide_reason_reveals_by_pad_but_never_exposes_select() {
        use super::super::super::super::focus::{Dir, Scroller};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let clip = Rect::from_min_size(pos2(400.0, 40.0), vec2(190.0, 130.0));
        let span = Rangef::new(clip.left(), clip.right());
        let reason = guide_row_id(SAVE_CLIP_UNAVAILABLE);
        let chord = guide_row_id(SAVE_CLIP_CHORD);
        let mut model = full();
        model.keyboard = false;
        model.screenshot = false;
        model.brightness = false;
        model.magnifier = false;
        model.open_game_menu = false;

        let mut frame = |focus: &mut Focus, dir, scroll, ready, press| {
            let mut m = model;
            m.save_clip = ready;
            let mut bottom = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                |ui| {
                    focus.begin_drawer(ui, dir, press, |_| false, false);
                    bottom = draw_help(
                        ui, focus, clip, span, clip.top() - scroll, 1.5, true, Place::Page, &m,
                    );
                    focus.end(&[id(0)], id(0));
                    for i in [id(0), reason, chord] {
                        assert!(ui.ctx().read_response(i).is_none(), "static row offered Select");
                    }
                },
            );
            textures.finish(&mut out);
            (bottom, out)
        };

        let mut focus = Focus::default();
        focus.current = Some(id(0));
        frame(&mut focus, None, 0.0, false, false);
        let (bottom, _) = frame(&mut focus, Some(Dir::Down), 0.0, false, false);
        assert_eq!(focus.current, Some(reason));
        assert!(!focus.exists(chord), "do not advertise an unsupported chord");
        let (row, _) = focus.focused().unwrap();
        assert!(!clip.contains_rect(row));

        // Same reveal coordinates and margins as the production QAM host.
        let mut scroll = Scroller::default();
        scroll.reveal(row.top() - clip.top(), row.bottom() - clip.top(), clip.height(), 42.0);
        scroll.clamp(bottom - clip.top(), clip.height());
        assert!(scroll.target > 0.0);

        let (_, out) = frame(&mut focus, None, scroll.target, false, true);
        assert_eq!(focus.current, Some(reason));
        assert!(clip.expand(0.5).contains_rect(focus.focused().unwrap().0));
        let caption = super::super::super::super::save30_unavailable_caption();
        assert!(out.shapes.iter().any(|s| has_text(&s.shape, &caption)));

        frame(&mut focus, None, scroll.target, true, true);
        assert_eq!(focus.current, Some(chord), "capability recovery keeps the same scroll position");
        assert!(!focus.exists(reason));
        frame(&mut focus, None, scroll.target, false, false);
        assert_eq!(focus.current, Some(reason), "a lost witness restores the reason, not a stale chord");
        frame(&mut focus, Some(Dir::Up), scroll.target, false, false);
        assert_eq!(focus.current, Some(id(0)));
    }

    fn has_visible_exact_text(shape: &Shape, clip: Rect, text: &str) -> bool {
        match shape {
            Shape::Text(g) => {
                let ink = g.galley.mesh_bounds.translate(g.pos.to_vec2());
                g.galley.job.text == text
                    && !g.galley.elided
                    && ink.is_positive()
                    && clip.contains_rect(ink)
            }
            Shape::Vec(children) => children
                .iter()
                .any(|child| has_visible_exact_text(child, clip, text)),
            _ => false,
        }
    }

    #[test]
    fn m35b_help_heading_requires_visible_unelided_localized_text() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 540.0));
        let heading = Rect::from_min_size(pos2(40.0, 40.0), vec2(310.0, 44.0));
        let source = i18n::tr_for_code("fr", "STEAM Shortcuts");
        let title = "RACCOURCIS STEAM";

        for (header, clip, should_be_visible) in [
            (heading, screen, true),
            (Rect::from_min_size(heading.min, vec2(36.0, 44.0)), screen, false),
            (heading, Rect::from_min_max(screen.min, pos2(76.0, screen.bottom())), false),
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    primitives::sp_section_header(&ui.painter().with_clip_rect(clip), header, source, 1.5);
                },
            );
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|s| has_text(&s.shape, title)));
            assert!(!out.shapes.iter().any(|s| has_text(&s.shape, source)));
            assert_eq!(
                out.shapes
                    .iter()
                    .any(|s| has_visible_exact_text(&s.shape, s.clip_rect, title)),
                should_be_visible
            );
        }
    }

    #[test]
    fn m4_help_alternates_paint_real_glyphs_and_never_register_unavailable_rows() {
        let title = t!("STEAM Shortcuts").to_uppercase();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut out);
        assert!(focus.exists(id(0)) && focus.exists(id(1)) && focus.exists(id(2)));
        assert!(!focus.exists(id(3)) && !focus.exists(id(4)));
        assert!(focus.exists(guide_row_id(SAVE_CLIP_UNAVAILABLE)));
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

        assert!(
            out.shapes
                .iter()
                .any(|s| has_visible_exact_text(&s.shape, s.clip_rect, &title)),
            "Controller sheet did not paint the full shortcut title: {title}"
        );

        m.family = GlyphFamily::Keyboard;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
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
        textures.finish(&mut out);
        assert!(y > 40.0 && y < screen.bottom(), "keyboard sheet is not empty");
        assert!((0..7).all(|i| !focus.exists(id(i))));
        assert!(!focus.exists(guide_row_id(SAVE_CLIP_UNAVAILABLE)));
        assert!(!out.shapes.iter().any(|shape| has_text(&shape.shape, "Guide")));
        assert!(
            out.shapes
                .iter()
                .any(|s| has_visible_exact_text(&s.shape, s.clip_rect, &title)),
            "Keyboard sheet did not paint the full shortcut title: {title}"
        );
        for label in [
            format!("F2 · {}", t!("Quick Access")),
            format!("Esc · {}", t!("Back")),
        ] {
            assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, &label)), "missing {label}");
        }
        for key in ["help-key-quick-access", "help-key-back"] {
            let anchor = guide_row_id(key).with(0);
            assert!(focus.exists(anchor), "missing passive keyboard read stop");
            assert!(ctx.read_response(anchor).is_none(), "passive read stop offered Select");
        }
    }

    #[test]
    fn m27l_help_live_abxy_swap_controller_switch_and_game_exit_paint_and_focus() {
        use super::super::super::super::focus::Scroller;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0));
        let full_clip = Rect::from_min_size(pos2(400.0, 20.0), vec2(280.0, 840.0));
        let theme = ui::Theme::daylight();
        let back_id = guide_row_id("help-detail-back");
        let reason_id = guide_row_id(SAVE_CLIP_UNAVAILABLE);
        let back_style = |scale: f32| ActionStyle {
            min_height: paint::row_height(40.0, scale),
            gap: 12.0 * scale,
            font: 16.0 * scale,
            pad_x: 10.0 * scale,
            pad_y: 6.0 * scale,
            radius: 2.0 * scale,
            emphasize_focus: false,
        };

        let mut focus = Focus::default();
        let mut paint_guide = |focus: &mut Focus,
                               clip: Rect,
                               scroll_y: f32,
                               scale: f32,
                               model: &HelpModel,
                               press: bool| {
            let mut back_result = (false, false);
            let mut back_has_response = false;
            let mut any_shortcut_response = false;
            let mut help_bottom = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    ..Default::default()
                },
                |ui| {
                    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                    body.set_clip_rect(clip);
                    focus.begin(&body, None, press);
                    let mut rows_ctx = super::super::DrawerRows {
                        ui: &body,
                        theme: &theme,
                        focus,
                        clip,
                        span: clip.x_range(),
                        y: clip.top() - scroll_y,
                        s: scale,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    back_result = draw_action(
                        &mut rows_ctx,
                        back_id,
                        t!("Back"),
                        true,
                        back_style(scale),
                    );
                    // Inspect this paint, not read_response's fallback to the previous one.
                    back_has_response = body.ctx().viewport(|v| v.this_pass.widgets.get(back_id).is_some());
                    help_bottom = draw_help(
                        rows_ctx.ui,
                        rows_ctx.focus,
                        rows_ctx.clip,
                        rows_ctx.span,
                        rows_ctx.y,
                        rows_ctx.s,
                        rows_ctx.active,
                        rows_ctx.place,
                        model,
                    );
                    rows_ctx.focus.end(&[back_id], back_id);
                    any_shortcut_response = body.ctx().viewport(|v| {
                        (0..7).map(id).chain(std::iter::once(reason_id))
                            .any(|row_id| v.this_pass.widgets.get(row_id).is_some())
                    });
                },
            );
            textures.finish(&mut out);
            (
                back_result,
                back_has_response,
                any_shortcut_response,
                help_bottom,
                out.shapes,
            )
        };

        // 1. Live ABXY swap on Xbox: face_roles/rows and painted badges stay in sync.
        let mut model = full();
        focus.current = Some(id(6));
        let (back, back_resp, shortcut_resp, _, shapes) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, false);
        assert_eq!(back, (false, true));
        assert!(back_resp && !shortcut_resp);
        assert_eq!(focus.current, Some(id(6)));
        assert_eq!(model.face_roles(), (paint::FaceAction::Confirm, paint::FaceAction::Back));
        for text in ["Guide", "A", "B", "RB", "LB", "1500 ms", t!("Force quit current game")] {
            assert!(shapes.iter().any(|s| has_text(&s.shape, text)), "missing {text}");
        }

        // Toggle swap_ab without ARM64 physical-south collision: focus remains on id(6).
        model.swap_ab = true;
        let (_, _, shortcut_resp, _, shapes) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, false);
        assert!(!shortcut_resp);
        assert_eq!(focus.current, Some(id(6)));
        assert_eq!(model.face_roles(), (paint::FaceAction::Back, paint::FaceAction::Confirm));
        assert_eq!(rows(&model)[0].glyph, SteamGlyph::FaceBack);
        assert_eq!(rows(&model)[6].glyph, SteamGlyph::FaceConfirm);
        assert!(shapes.iter().any(|s| has_text(&s.shape, "1500 ms")));

        // ARM64 physical-south collision retires id(6) and redirects to Back without activating it.
        model.physical_south_quick_access = true;
        let (back, _, shortcut_resp, _, shapes) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, true);
        assert_eq!(back, (false, true), "same-frame redirect must not activate Back");
        assert!(!shortcut_resp);
        assert!(!focus.exists(id(6)));
        assert_eq!(focus.current, Some(back_id));
        assert!(focus.moved);
        assert!(!shapes.iter().any(|s| has_text(&s.shape, "1500 ms")));
        assert!(!shapes.iter().any(|s| has_text(&s.shape, t!("Force quit current game"))));

        // 2. Active controller family switches update real painted glyphs while keeping focus row.
        model.physical_south_quick_access = false;
        focus.current = Some(id(0));
        for (family, expected_guide, expected_rb, expected_lb) in [
            (GlyphFamily::Nintendo, "HOME", "R", "L"),
            (GlyphFamily::PlayStation, "PS", "R1", "L1"),
            (GlyphFamily::SteamDeck, "STEAM", "RB", "LB"),
            (GlyphFamily::Xbox, "Guide", "RB", "LB"),
        ] {
            model.family = family;
            let (_, _, shortcut_resp, _, shapes) =
                paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, false);
            assert!(!shortcut_resp);
            assert_eq!(focus.current, Some(id(0)));
            for token in [expected_guide, expected_rb, expected_lb] {
                assert!(
                    shapes.iter().any(|s| has_text(&s.shape, token)),
                    "family {family:?} missing {token}"
                );
            }
        }

        // 3. Game exit retires force-quit and screenshot rows to Back, and swaps save-clip to reason.
        focus.current = Some(id(3));
        model.save_clip = false;
        let (_, _, shortcut_resp, _, _) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, false);
        assert!(!shortcut_resp);
        assert_eq!(focus.current, Some(reason_id));
        assert!(!focus.exists(id(3)) && focus.exists(reason_id));

        focus.current = Some(id(2));
        model.screenshot = false;
        let (back, _, shortcut_resp, _, _) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, true);
        assert_eq!(back, (false, true));
        assert!(!shortcut_resp);
        assert_eq!(focus.current, Some(back_id));
        assert!(!focus.exists(id(2)));

        focus.current = Some(id(6));
        model.open_game_menu = false;
        let (back, _, shortcut_resp, _, shapes) =
            paint_guide(&mut focus, full_clip, 0.0, 1.0, &model, true);
        assert_eq!(back, (false, true));
        assert!(!shortcut_resp);
        assert_eq!(focus.current, Some(back_id));
        assert!(!focus.exists(id(6)));
        assert!(!shapes.iter().any(|s| has_text(&s.shape, t!("Force quit current game"))));

        // 4. Short scaled screen + controller disconnect to Keyboard:
        //    Back starts scrolled above the viewport (no Response, no confirm),
        //    disconnect redirects focus to Back, reveal brings it into clip, fresh A activates.
        let short_clip = Rect::from_min_size(pos2(400.0, 80.0), vec2(220.0, 64.0));
        let mut live = full();
        focus.current = Some(id(6));
        let (back, back_resp, shortcut_resp, _, _) =
            paint_guide(&mut focus, short_clip, 180.0, 1.75, &live, false);
        assert_eq!(back, (false, false));
        assert!(!back_resp && !shortcut_resp, "clipped Back and static rows must not expose Select");

        live.family = GlyphFamily::Keyboard;
        let (back, back_resp, shortcut_resp, bottom, shapes) =
            paint_guide(&mut focus, short_clip, 180.0, 1.75, &live, true);
        assert_eq!(back, (false, false));
        assert!(!back_resp && !shortcut_resp);
        assert_eq!(focus.current, Some(back_id));
        assert!(focus.moved);
        assert!(
            !shapes.iter().any(|s| has_text(&s.shape, "Guide")),
            "Keyboard family must not paint a controller Guide badge"
        );
        let (back_rect, _) = focus.focused().expect("redirected Back row geometry");
        assert!(!short_clip.contains_rect(back_rect));
        assert!(bottom > back_rect.bottom(), "keyboard text still occupies scrollable content");
        assert!(focus.exists(guide_row_id("help-key-back").with(0)));

        let mut scroller = Scroller::default();
        scroller.pos = 180.0;
        scroller.target = 180.0;
        scroller.reveal(
            back_rect.top() - short_clip.top() + 180.0,
            back_rect.bottom() - short_clip.top() + 180.0,
            short_clip.height(),
            12.0,
        );
        let (back, back_resp, _, _, _) =
            paint_guide(&mut focus, short_clip, scroller.target, 1.75, &live, true);
        assert_eq!(back, (true, true));
        assert!(back_resp);
    }

    #[test]
    fn w53_m42n_long_controller_hint_reads_in_pages_and_retires_on_return() {
        use super::super::super::super::focus::Dir;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let clip = Rect::from_min_size(pos2(400.0, 40.0), vec2(132.0, 96.0));
        let stop = id(6);
        let back = guide_row_id("help-detail-back");
        let theme = ui::Theme::daylight();
        crate::builtin::with_language(i18n::Lang::French, || {
            let mut focus = Focus::default();
            focus.current = Some(stop);
            let mut time = 1.0;
            let mut frame = |focus: &mut Focus, model: &HelpModel, active, reviewable, dir, press| {
                time += 0.1;
                let mut receipt = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen), focused: true, time: Some(time),
                        ..Default::default()
                    },
                    |ui| {
                        let mut body = ui.new_child(egui::UiBuilder::new()
                            .id_salt("m42n-guide-test").max_rect(clip));
                        body.set_clip_rect(clip);
                        focus.begin_drawer(&body, dir, press, |_| false, false);
                        let mut rows = super::super::DrawerRows {
                            ui: &body, theme: &theme, focus, clip, span: clip.x_range(),
                            y: clip.top(), s: 1.5, active, place: Place::Page, open_style: true,
                        };
                        let (returned, _) = draw_action(&mut rows, back, "Retour", true, ActionStyle {
                            min_height: 44.0, gap: 12.0, font: 22.0, pad_x: 8.0,
                            pad_y: 4.0, radius: 2.0, emphasize_focus: false,
                        });
                        draw_qam_help(rows.ui, rows.focus, rows.clip, rows.span, rows.y, rows.s,
                            active, rows.place, model, reviewable);
                        let id = rows.focus.current;
                        let has_widget = id.is_some_and(|id| id != back &&
                            body.ctx().viewport(|v| v.this_pass.widgets.get(id).is_some()));
                        receipt = Some((returned, id, rows.focus.focused().map(|(rect, _)| rect),
                            has_widget, rows.focus.exists(stop), rows.focus.take_press()));
                    },
                );
                textures.finish(&mut out);
                receipt.expect("painted a help pass")
            };
            let mut model = full();
            model.family = GlyphFamily::Nintendo;
            let (returned, first, first_rect, widget, present, _) =
                frame(&mut focus, &model, true, true, None, false);
            assert!(!returned && present && !widget);
            assert_eq!(first, Some(stop));
            assert!(first_rect.unwrap().height() < clip.height());
            let (returned, next, next_rect, widget, present, unclaimed) =
                frame(&mut focus, &model, true, true, Some(Dir::Down), true);
            assert!(!returned && !widget && present && !unclaimed);
            assert_ne!(next, Some(stop), "the wrapped tail must be reachable");
            assert_ne!(next, Some(back));
            assert!(next_rect.unwrap().center().y > first_rect.unwrap().center().y);
            assert!(next_rect.unwrap().height() <= clip.height());

            // The owner changed behind the cover. A covered pass cannot
            // retarget the hidden reader or deliver an old confirm to Back.
            model.swap_ab = true;
            model.physical_south_quick_access = true;
            let (returned, still, _, _, present, _) =
                frame(&mut focus, &model, false, false, None, false);
            assert!(!returned && !present);
            assert_eq!(still, next);

            let (returned, current, _, _, present, unclaimed) =
                frame(&mut focus, &model, true, false, None, true);
            assert!(!returned && !present && !unclaimed);
            assert_eq!(current, Some(back), "retire the exact obsolete caption continuation");
            let (returned, _, _, _, _, _) = frame(&mut focus, &model, true, false, None, true);
            assert!(returned, "a fresh confirm on the actual Back control still works");
        });
    }

    #[test]
    fn w53_m43p_help_keeps_keyboard_hint_on_reflow_and_retires_it_on_pad_return() {
        use super::super::super::super::focus::Dir;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::daylight();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 440.0));
        let narrow = Rect::from_min_size(pos2(370.0, 25.0), vec2(66.0, 90.0));
        let wide = Rect::from_min_size(narrow.min, vec2(310.0, 320.0));
        let back = guide_row_id("help-detail-back");
        let esc = guide_row_id("help-key-back").with(0usize);
        let f2 = guide_row_id("help-key-quick-access").with(0usize);

        crate::builtin::with_language(i18n::Lang::English, || {
            let mut focus = Focus::default();
            focus.current = Some(back);
            let mut keyboard = full();
            keyboard.family = GlyphFamily::Keyboard;
            let mut pad = keyboard;
            pad.family = GlyphFamily::Nintendo;
            let mut time = 1.0;
            let mut frame = |focus: &mut Focus, model: &HelpModel, clip: Rect, s, dir, press| {
                time += 0.1;
                let mut receipt = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, time: Some(time),
                    ..Default::default()
                }, |ui| {
                    let mut body = ui.new_child(egui::UiBuilder::new()
                        .id_salt("m43p-help-route-return").max_rect(clip));
                    body.set_clip_rect(clip);
                    focus.begin_drawer(&body, dir, press, |_| false, false);
                    let mut rows = super::super::DrawerRows {
                        ui: &body, theme: &theme, focus, clip, span: clip.x_range(),
                        y: clip.top(), s, active: true, place: Place::Page, open_style: true,
                    };
                    let (activated, full) = draw_action(&mut rows, back, "Back", true, ActionStyle {
                        min_height: 44.0, gap: 12.0, font: 18.0, pad_x: 7.0,
                        pad_y: 4.0, radius: 2.0, emphasize_focus: false,
                    });
                    draw_qam_help(rows.ui, rows.focus, rows.clip, rows.span, rows.y, rows.s,
                        rows.active, rows.place, model, true);
                    // Check the explicit route before Focus::end may pick a
                    // generic geometry fallback for a retired ID.
                    let selected = rows.focus.current;
                    let geometry = rows.focus.focused().map(|(rect, _)| rect);
                    let passive = rows.focus.reader_visible_focus(ui.ctx()).is_none();
                    let unclaimed = rows.focus.take_press();
                    rows.focus.end(&[back], back);
                    receipt = Some((activated, full, selected, geometry, passive, unclaimed));
                });
                textures.finish(&mut out);
                receipt.expect("painted a Help pass")
            };

            let land = frame(&mut focus, &keyboard, narrow, 2.0, None, false);
            assert!(!land.0 && land.1 && land.2 == Some(back));
            let first = frame(&mut focus, &keyboard, narrow, 2.0, Some(Dir::Down), false);
            assert_eq!(first.2, Some(esc));

            // Navigate how the real drawer does, using last-pass reading order.
            // Reach F2, then a distinct page in that same wrapped hint.
            let mut visited = Vec::new();
            let mut first_f2 = None;
            let continuation = (0..32).find_map(|_| {
                let moved = frame(&mut focus, &keyboard, narrow, 2.0, Some(Dir::Down), false);
                let id = moved.2.expect("a Help read stop");
                assert!(!moved.0 && moved.4);
                assert!(!visited.contains(&id));
                visited.push(id);
                if let Some(first_f2) = first_f2 {
                    let next = moved.3.expect("continuation has geometry");
                    assert!(next.top() > first_f2 && next.height() <= narrow.height());
                    Some(id)
                } else {
                    if id == f2 {
                        first_f2 = Some(moved.3.expect("F2 has geometry").top());
                    }
                    None
                }
            }).expect("narrow high-scale F2 caption has a second page");
            assert_ne!(continuation, f2);
            let held = frame(&mut focus, &keyboard, narrow, 2.0, None, true);
            assert_eq!((held.0, held.2, held.4, held.5), (false, Some(continuation), true, false));

            let resized = frame(&mut focus, &keyboard, wide, 1.0, None, true);
            assert_eq!((resized.0, resized.2, resized.4, resized.5), (false, Some(f2), true, false));
            assert!(wide.contains_rect(resized.3.expect("resized hint has geometry")));

            let replug = frame(&mut focus, &pad, wide, 1.0, None, true);
            assert_eq!((replug.0, replug.2, replug.5), (false, Some(back), false));
            assert!(wide.contains_rect(replug.3.expect("the actual Back is registered")));
            let neutral = frame(&mut focus, &pad, wide, 1.0, None, false);
            assert!(!neutral.0 && neutral.1 && neutral.2 == Some(back));
            assert!(frame(&mut focus, &pad, wide, 1.0, None, true).0);
        });
    }

    #[test]
    fn m27l_disabled_action_never_exposes_confirm_and_short_pad_tightens_above_floor() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let short_clip = Rect::from_min_size(pos2(380.0, 80.0), vec2(180.0, 52.0));
        let theme = ui::Theme::daylight();
        let disabled_id = Id::unique("m27l-disabled-action");
        let tight_id = Id::unique("m27l-tight-action");
        let style = ActionStyle {
            min_height: 84.0,
            gap: 12.0,
            font: 32.0,
            pad_x: 12.0,
            pad_y: 16.0,
            radius: 2.0,
            emphasize_focus: true,
        };

        let mut focus = Focus::default();
        focus.current = Some(disabled_id);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                focused: true,
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, true);
                let mut rows_ctx = super::super::DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: short_clip,
                    span: short_clip.x_range(),
                    y: short_clip.top(),
                    s: 2.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let (accepted, full) =
                    draw_action(&mut rows_ctx, disabled_id, "Unavailable action", false, style);
                assert_eq!((accepted, full), (false, false));
                assert!(!rows_ctx.focus.exists(disabled_id));
                assert!(ui.ctx().read_response(disabled_id).is_none());
            },
        );
        textures.finish(&mut out);

        // Tight vertical padding on a 52px short viewport still fits above the 44px touch floor.
        focus.current = Some(tight_id);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                focused: true,
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, true);
                let mut rows_ctx = super::super::DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: short_clip,
                    span: short_clip.x_range(),
                    y: short_clip.top(),
                    s: 2.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let (accepted, full) = draw_action(
                    &mut rows_ctx,
                    tight_id,
                    "Return to guide",
                    true,
                    style,
                );
                let row_h = rows_ctx.y - short_clip.top() - style.gap;
                assert!(row_h >= paint::MIN_HIT_TARGET_PX && row_h <= short_clip.height());
                assert_eq!((accepted, full), (true, true));
                assert!(ui.ctx().read_response(tight_id).is_some());
            },
        );
        textures.finish(&mut out);
    }

    #[test]
    fn m54o_wrapped_help_entry_switch_retires_old_contact_and_preserves_fresh_back() {
        use super::super::super::super::focus::Dir;
        let theme = ui::Theme::daylight();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0));
        let wide = Rect::from_min_size(pos2(500.0, 30.0), vec2(330.0, 650.0));
        let narrow = Rect::from_min_size(wide.min, vec2(230.0, 650.0));
        let guide = guide_row_id("gap12-replay");
        let discussions = guide_row_id("help-report-discussions");
        let support = guide_row_id("gap12-support");
        let back = guide_row_id("help-detail-back");
        let title = "Consulter les discussions de la communaute et revenir a l'aide.";
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        focus.current = Some(guide);
        let mut time = 1.0;
        let mut frame = |focus: &mut Focus, clip: Rect, ids: [Id; 2], active: bool,
                         dir: Option<Dir>, press: bool, events: Vec<egui::Event>| {
            time += 0.1;
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(time), events,
                ..Default::default()
            }, |ui| {
                let mut body = ui.new_child(egui::UiBuilder::new()
                    .id_salt("m54o-context-route").max_rect(clip));
                body.set_clip_rect(clip);
                focus.begin_drawer(&body, dir, press, |_| false, false);
                let s = 1.5;
                let style = ActionStyle { min_height: 76.0, gap: 16.0,
                    font: 24.0, pad_x: 12.0, pad_y: 8.0, radius: 2.0,
                    emphasize_focus: true };
                let mut rows = super::super::DrawerRows { ui: &body, theme: &theme,
                    focus, clip, span: clip.x_range(), y: clip.top(), s, active,
                    place: Place::Page, open_style: true };
                let first = draw_action(&mut rows, ids[0], title, true, style);
                let first_rect = Rect::from_min_max(clip.min,
                    pos2(clip.right(), rows.y - style.gap));
                let second = draw_action(&mut rows, ids[1], "Back", true, style);
                rows.focus.end(&ids, ids[1]);
                result = Some((first, second, first_rect, rows.focus.current));
            });
            textures.finish(&mut out);
            let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == title => Some(t),
                _ => None,
            }).expect("complete wrapped Help caption");
            assert!(!text.galley.elided && text.galley.rows.len() > 1);
            result.unwrap()
        };
        // Guide press is cancelled by the route replacement even if the
        // discussions row occupies the same position and paints the same long label.
        let first = frame(&mut focus, wide, [guide, support], true, None, false, vec![]);
        assert_eq!(first.0, (false, true));
        let p = first.2.center();
        let edge = |pressed| egui::Event::PointerButton { pos: p, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        assert!(!frame(&mut focus, wide, [guide, support], true, None, false,
            vec![egui::Event::PointerMoved(p), edge(true)]).0.0);
        // Host enters a new Help view with fresh Focus; old input must not
        // activate the new discussions/back rows, even with a simultaneous A.
        focus = Focus::default();
        focus.current = Some(back);
        let old = frame(&mut focus, wide, [discussions, back], true, None, true, vec![edge(false)]);
        assert_eq!(old.2, first.2);
        assert!(!old.0.0 && !old.1.0, "retired guide contact cannot open another route");
        assert_eq!(old.3, Some(back));
        let idle = frame(&mut focus, narrow, [discussions, back], true, None, false, vec![]);
        assert!(!idle.0.0 && !idle.1.0 && idle.2.width() < first.2.width());
        let up = frame(&mut focus, narrow, [discussions, back], true, Some(Dir::Up), false, vec![]);
        assert_eq!(up.3, Some(discussions));
        // A covered Help painter can still register focus geometry but not
        // open the discussion. A fresh visible A is a distinct accepted action.
        let covered = frame(&mut focus, narrow, [discussions, back], false, None, true, vec![]);
        assert!(!covered.0.0 && !covered.1.0);
        let live = frame(&mut focus, narrow, [discussions, back], true, None, true, vec![]);
        assert!(live.0.0 && !live.1.0);
        let down = frame(&mut focus, narrow, [discussions, back], true, Some(Dir::Down), false, vec![]);
        assert_eq!(down.3, Some(back));
        let returned = frame(&mut focus, narrow, [discussions, back], true, None, true, vec![]);
        assert!(returned.1.0 && !returned.0.0);
        // No-game/root re-entry restores the original support/guide targets;
        // a new click on the wrapped entry is not swallowed by the retired tap.
        focus = Focus::default();
        focus.current = Some(guide);
        let root = frame(&mut focus, wide, [guide, support], true, None, false, vec![]);
        assert_eq!(root.2, first.2);
        assert!(!frame(&mut focus, wide, [guide, support], true, None, false,
            vec![edge(true)]).0.0);
        let fresh = frame(&mut focus, wide, [guide, support], true, None, false, vec![edge(false)]);
        assert!(fresh.0.0 && !fresh.1.0);
    }

}
