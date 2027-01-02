//! Game Properties rail and body geometry. Rail profile selection uses only
//! the supplied viewport and runtime interface facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailProfile {
    Existing,
    OdinWide,
}

/// Keep the reference D01 sheet when all captions and targets fit. Its rows
/// have a fixed height and center on focus; a clipped edge is not a choice.
pub(super) fn controller_picker_reflow(view: [f32; 2], scale: f32, row_height: f32,
    widest_label: f32, rows_including_cancel: usize, text_percent: u8) -> bool {
    let [width, height] = view;
    if text_percent > 100 || ![width, height, scale, row_height].into_iter()
        .all(|n| n.is_finite() && n > 0.0) || !widest_label.is_finite()
        || widest_label < 0.0 || rows_including_cancel < 2 {
        return true;
    }
    // Same 14 CSS px side pads, 22 px checked-value space, and separator
    // as paint_properties_d01_dropdown. Account for the full final Cancel.
    let label_width = (420.0 * scale).min(width - 32.0 * scale) - 50.0 * scale;
    let stack = row_height * rows_including_cancel as f32 + (2.0 * scale).max(1.0);
    widest_label > label_width || stack > height - 30.0 * scale
}

impl RailProfile {
    /// `interface` is present only on an uncovered, verified Odin detail route.
    /// Use the full screen for aspect, and the actual body for usable room.
    pub(crate) fn for_view(
        screen: [f32; 2], body: [f32; 2], scale: f32, ppp: f32, interface: Option<bool>,
    ) -> Self {
        let [w, h] = screen;
        let [bw, bh] = body;
        let valid = [w, h, bw, bh, scale, ppp].into_iter().all(|v| v.is_finite() && v > 0.0);
        if valid && interface == Some(false) && w >= h
            && bw >= 760.0 * scale && bh >= 330.0 * scale
        {
            Self::OdinWide
        } else {
            Self::Existing
        }
    }

    /// A fixed pitch keeps the same row under the same label even when the
    /// game exposes DLC/Workshop. Overflow is handled by the real rail scroller.
    /// `OdinWide` uses the exact 42 CSS px pitch (`59.64 px` at 1.42× single scale)
    /// without inflating fractional/HiDPI `s <= 1.0` scales to 48 pt.
    pub(crate) fn row_height(self, available: f32, count: usize, s: f32, floor: f32) -> f32 {
        match self {
            Self::OdinWide => (42.0 * s).max(floor),
            Self::Existing => {
                let preferred = (42.0 * s).max((48.0 * s).min(48.0)).max(floor);
                (available / count.max(1) as f32).clamp(floor, preferred)
            }
        }
    }

    /// Preserve the title/header even in an extremely short body, borrowing
    /// only the bottom padding when a complete minimum target will fit.
    pub(crate) fn rows_bottom(self, rows_top: f32, nav_bottom: f32, s: f32, floor: f32) -> f32 {
        let preferred = (nav_bottom - 8.0 * s).max(rows_top);
        preferred.max((rows_top + floor).min(nav_bottom))
    }
    /// Logical leading inset and em scale; selected type grows from its own
    /// leading edge, not about the center of the hit target.
    /// Aligned to `tb1d2.properties.*` (1353×761 @ 1.42 DPR): selected x=30.0 CSS px
    /// at 1.10× (`CATEGORY_SCALE`), unselected x=32.5 CSS px at 1.0×.
    pub(crate) fn label(self, selected: bool, s: f32, existing_inset: f32) -> (f32, f32) {
        match (self, selected) {
            (Self::OdinWide, true) => (30.0 * s, 1.10),
            (Self::OdinWide, false) => (32.5 * s, 1.0),
            (Self::Existing, _) => (existing_inset, 1.0),
        }
    }
}

/// Vertical metrics of the data-driven wide Properties controls. Points are relative
/// to the scrolling page origin, so the same bands are used for hit testing and paint.
#[derive(Clone, Copy)]
pub(crate) struct WideBody {
    pub top: f32,
    pub unit: f32,
}

impl WideBody {
    /// Page heading top (`74.0 CSS px` in `tb1d2.properties.*`, `+34.0` below 40px top bar).
    pub fn title(self) -> f32 { self.top + 34.0 * self.unit }
    /// First content card/block top (`122.0 CSS px`, `+82.0` below 40px top bar).
    pub fn first(self) -> f32 { self.top + 82.0 * self.unit }
    /// Betas table header `(y, height)` (`182.0 CSS px`, `h=45.0 CSS px`).
    pub fn version_header(self) -> (f32, f32) {
        (self.first() + 60.0 * self.unit, 45.0 * self.unit)
    }
    /// First beta version row top (`231.5 CSS px`, `+4.5` below table header).
    pub fn versions_start(self) -> f32 {
        let (y, h) = self.version_header();
        y + h + 4.5 * self.unit
    }
    /// Uniform beta version row height (`54.0 CSS px`, floored by interactive hit target).
    pub fn version_height(self, _index: usize, floor: f32) -> f32 {
        (54.0 * self.unit).max(floor)
    }
    /// Overflow text remains in its own column; date can fall below it in a
    /// very narrow pane without shrinking or moving the radio hit band.
    pub fn beta_text_width(self, width: f32, left: f32, right: f32, split_date: bool) -> f32 {
        let reserve = if split_date { width * 0.26 + 5.0 * self.unit } else { 0.0 };
        (width - left - right - reserve).max(1.0)
    }

    pub fn beta_wrapped_height(self, minimum: f32, name: f32, description: Option<f32>, stacked_date: Option<f32>) -> f32 {
        let extra = |lines: Option<f32>| lines.map_or(0.0, |h| h + 2.0 * self.unit);
        minimum.max(name + extra(description) + extra(stacked_date) + 18.0 * self.unit)
    }

    /// A private Beta keyboard owns a viewport overlay, not the scrolling
    /// right pane. Admit only a complete visible source field; the overlay
    /// itself is constrained to the actual viewport rather than the body.
    pub fn beta_overlay_bounds(
        screen: egui::Rect, viewport: egui::Rect, source_clip: egui::Rect, field: egui::Rect,
    ) -> Option<egui::Rect> {
        let valid = |r: egui::Rect| r.is_finite() && r.is_positive();
        if ![screen, viewport, source_clip, field].into_iter().all(valid) { return None; }
        let bounds = screen.intersect(viewport);
        let source = source_clip.intersect(bounds);
        (valid(bounds) && valid(source) && source.contains(field.min) && source.contains(field.max))
            .then_some(bounds)
    }

    /// Keep a pending/rejected/granted check in its original body coordinate space.
    /// The measured result (status, private-install notice, and granted rows)
    /// may sit below stacked input/check controls at 142%/150%.
    /// A one-shot reveal includes the actual text, never an invented hit row.
    pub fn beta_result_reveal(
        field: egui::Rect, status: egui::Rect, viewport: egui::Rect, scroll: f32,
    ) -> Option<(f32, f32, f32)> {
        if ![field, status, viewport].into_iter().all(|r| r.is_finite() && r.is_positive())
            || !scroll.is_finite() || scroll < 0.0 { return None; }
        let region = field.union(status);
        let start = region.top() - viewport.top() + scroll;
        Some((start, start + region.height(), viewport.height()))
    }

    /// Combine rendered private-check result regions (status line, unchanged
    /// notice, and granted branch rows) into a single valid bounding box.
    pub fn beta_result_bounds(rects: impl IntoIterator<Item = egui::Rect>) -> Option<egui::Rect> {
        let mut bounds: Option<egui::Rect> = None;
        for rect in rects {
            if !rect.is_finite() || !rect.is_positive() {
                continue;
            }
            bounds = Some(match bounds {
                Some(acc) => acc.union(rect),
                None => rect,
            });
        }
        bounds
    }

    /// Field caption, optional explanation, inset selector and bottom padding.
    /// Matches `tb1d2.properties.updates`: well at `+38/+66`, height `56`, bottom `+12` CSS px.
    pub fn selector(self, y: f32, help: bool) -> (f32, f32, f32) {
        let well_y = y + (if help { 66.0 } else { 38.0 }) * self.unit;
        let well_h = (56.0 * self.unit).max(44.0);
        (well_y, well_h, well_y + well_h + 12.0 * self.unit)
    }
    /// Metadata readouts (App ID, build and installed-content update time)
    /// share the same baseline pitch as the reference page.
    pub fn update_metadata_pitch(self) -> f32 { 24.0 * self.unit }

    /// Leave the selector geometry unchanged for the inherited setting's
    /// second line. Explicit overrides stay vertically centered.
    pub fn selector_value_centers(self, center: f32, inherited: bool) -> (f32, Option<f32>) {
        if inherited {
            (center - 8.0 * self.unit, Some(center + 10.0 * self.unit))
        } else {
            (center, None)
        }
    }

    /// Standard inter-card gap across `tb1d2.properties.*` (`6.0 CSS px`).
    pub fn card_gap(self) -> f32 { 6.0 * self.unit }
    /// Single-line toggle card height (`46.0 CSS px` in `tb1d2.properties.{general,compatibility}`).
    pub fn single_card_height(self, floor: f32) -> f32 { (46.0 * self.unit).max(floor) }
    /// Two-line / dropdown / action-button card height (`64.0 CSS px` across `tb1d2.properties.*`).
    pub fn detail_card_height(self, floor: f32) -> f32 { (64.0 * self.unit).max(floor) }
    /// Sub-section heading height (`36.0 CSS px` in `tb1d2.properties.{compatibility,customization,general}`).
    pub fn subheading_height(self) -> f32 { 36.0 * self.unit }
}

pub(super) fn beta_display_description(raw: &str) -> std::borrow::Cow<'_, str> {
    // Change only layout line breaks, not the raw catalog string used by the
    // scoped branch-selection signature.
    if raw.contains('\r') {
        std::borrow::Cow::Owned(raw.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BetaVersionStatus {
    Installed,
    CurrentInstalled,
    Pending,
    Selected,
}

pub(super) fn beta_build_matches(row: (&str, u64), installed: (&str, u64)) -> bool {
    installed.1 != 0 && row == installed
}

pub(super) fn beta_version_status(
    row: (&str, u64), chosen: &str, installed: Option<(&str, u64)>, saved: Option<&str>,
) -> Option<BetaVersionStatus> {
    use BetaVersionStatus::*;
    // The radio and pending switch track branch names. Installation is a
    // stronger claim: only the current copy's exact manifest build can mark
    // this catalog row as installed, even if its branch name has not changed.
    let pending = saved == Some(chosen) && installed.is_some_and(|(name, _)| name != chosen);
    if installed.is_some_and(|proof| beta_build_matches(row, proof)) {
        Some(if pending { CurrentInstalled } else { Installed })
    } else if row.0 == chosen {
        Some(if pending { Pending } else { Selected })
    } else {
        None
    }
}

pub(super) fn beta_expanded_layout(reason: Option<&str>, date_stacked: bool,
    requires_detail: bool, name_width: f32, sub_width: f32, limit: f32) -> bool {
    reason.is_some() || date_stacked || requires_detail || name_width > limit || sub_width > limit
}

pub(super) fn beta_has_hard_break(name: &str, description: &str) -> bool {
    // Measuring natural width alone cannot distinguish two short lines
    // from one. The compact painters have only a one-line description slot.
    name.contains(['\r', '\n']) || description.contains(['\r', '\n'])
}

pub(super) fn beta_leading_target(row: egui::Rect, minimum: f32) -> egui::Rect {
    // The text can be taller than the viewport, but the leading radio hit
    // rectangle must still be fully revealable and require a fresh press.
    egui::Rect::from_min_size(row.min, egui::vec2(row.width(), minimum.min(row.height())))
}

pub(super) fn beta_restore_focus(pending: &mut Option<egui::Id>, target: egui::Id, preferred: &mut Option<egui::Id>,
    focus: &mut crate::bigpicture::focus::Focus) {
    if *pending != Some(target) { return; }
    *pending = None;
    *preferred = Some(target);
    // Apply only where the real target is painted. The page scroller
    // follows moved rows, not a preferred ID without real geometry.
    focus.take_press();
    focus.redirect_direction(target);
}

#[cfg(test)]
mod tests {
    use super::RailProfile::{self, Existing, OdinWide};

    // Bands verified against official 1080p goldens (`tb1d2.properties.{betas,updates}`:
    // 1353×761 @ 1.42 DPR, 40 CSS px top bar = 56.8 px).
    #[test]
    fn w200_scaled_bands_match_reference_and_move_with_scroll() {
        let a = super::WideBody { top: 40.0 * 1.42, unit: 1.42 };
        let (y, h) = a.version_header();
        let first = a.versions_start();
        for (actual, expected) in [
            (a.title(), 105.1),
            (a.first(), 173.2),
            (y, 258.4),
            (h, 63.9),
            (first, 328.7),
            (first + a.version_height(0, 44.0), 405.4),
            (first + a.version_height(0, 44.0) + a.version_height(1, 44.0), 482.1),
        ] {
            assert!((actual - expected).abs() < 0.2, "actual={actual} expected={expected}");
        }
        let (well0, height0, bottom0) = a.selector(a.first(), false);
        assert!((well0 - 227.2).abs() < 0.2 && (height0 - 79.5).abs() < 0.2 && (bottom0 - 323.8).abs() < 0.2);
        let (well1, height1, bottom1) = a.selector(bottom0 + 28.0 * 1.42, true);
        assert!((well1 - 457.2).abs() < 0.2 && (height1 - 79.5).abs() < 0.2 && (bottom1 - 553.8).abs() < 0.2);
    }

    #[test]
    fn w200_version_table_follows_scroll_unit_and_minimum_target() {
        for u in [1.0, 1.42, 1.5, 1.9] {
            let a = super::WideBody { top: 76.0, unit: u };
            let b = super::WideBody { top: -124.0, unit: u };
            let (y, h) = a.version_header();
            assert!(a.title() < a.first() && a.first() + 40.0 * u < y);
            assert!((a.versions_start() - y - h - 4.5 * u).abs() < 0.001);
            assert!((a.versions_start() - b.versions_start() - 200.0).abs() < 0.001);
            assert!(a.version_height(0, 44.0) >= 44.0);
        }
        let a = super::WideBody { top: 0.0, unit: 0.5 };
        assert_eq!(a.version_height(0, 44.0), 44.0);
    }

    #[test]
    fn w52_controller_picker_uses_reference_when_it_fits_and_scrollable_when_it_does_not() {
        use super::controller_picker_reflow as reflow;
        assert!(!reflow([1280.0, 720.0], 1.0, 48.0, 180.0, 4, 100));
        assert!(reflow([1280.0, 720.0], 1.0, 48.0, 400.0, 4, 100));
        assert!(reflow([1280.0, 720.0], 1.0, 48.0, 180.0, 4, 150));
        assert!(reflow([800.0, 235.0], 1.5, 72.0, 180.0, 4, 100));
        assert!(reflow([240.0, 720.0], 1.5, 72.0, 150.0, 4, 100));
        assert!(reflow([f32::NAN, 720.0], 1.0, 48.0, 90.0, 4, 100));
        for scale in [0.85, 1.0, 1.25, 1.5] {
            let row = 44.0_f32.max(48.0 * scale);
            let width = 420.0 * scale + 32.0 * scale;
            let height = 4.0 * row + (2.0 * scale).max(1.0) + 30.0 * scale;
            // Include floating-point tolerance around the exact measured fit.
            assert!(!reflow([width, height + 0.01], scale, row, 369.0 * scale, 4, 100));
            assert!(reflow([width, height - 0.01], scale, row, 369.0 * scale, 4, 100));
            assert!(reflow([width, height + 0.01], scale, row, 371.0 * scale, 4, 100));
        }
        assert!(reflow([1280.0, 720.0], 1.0, 48.0, -1.0, 4, 100));
        assert!(reflow([1280.0, 720.0], 1.0, 48.0, 90.0, 1, 100));
    }

    #[test]
    fn w39_beta_wrapping_preserves_action_band_and_keeps_date_out_of_the_name() {
        for unit in [0.71, 1.0, 1.25, 1.42, 1.5, 1.9] {
            let a = super::WideBody { top: 40.0, unit };
            let minimum = a.version_height(0, 44.0);
            for width in [120.0, 325.0, 650.0, 1200.0] {
                let left = (40.0 * unit).min(width * 0.22);
                let right = (9.0 * unit).min(width * 0.08);
                let split = a.beta_text_width(width, left, right, true);
                let stacked = a.beta_text_width(width, left, right, false);
                assert!(split > 0.0 && stacked > split);
                assert!(left + split + width * 0.26 + 5.0 * unit <= width - right + 0.001);
                assert!(a.beta_wrapped_height(minimum, 14.0 * unit, None, None) >= minimum);
                let tall = a.beta_wrapped_height(minimum, 220.0 * unit, Some(55.0 * unit), Some(21.0 * unit));
                assert!(tall > minimum && tall >= (220.0+55.0+21.0+18.0+4.0) * unit - 0.001);
            }
        }
    }

    #[test]
    fn w53_beta_same_name_catalog_newer_keeps_only_exact_installed_readback() {
        use super::{BetaVersionStatus::*, beta_build_matches, beta_version_status as status};
        let proof = ("preview-2026", 101);
        for (catalog_build, expected) in [(101, Installed), (203, Selected), (101, Installed)] {
            let row = (proof.0, catalog_build);
            assert_eq!(status(row, proof.0, Some(proof), Some(proof.0)), Some(expected));
            assert_eq!(beta_build_matches(row, proof), catalog_build == 101);
        }
        assert_eq!(status((proof.0, 101), "next", Some(proof), Some("next")), Some(CurrentInstalled));
        assert_eq!(status(("next", 101), "next", Some(proof), Some("next")), Some(Pending));
        assert_eq!(status((proof.0, 203), "next", Some(proof), Some("next")), None);
        assert_eq!(status((proof.0, 0), proof.0, Some((proof.0, 0)), Some(proof.0)), Some(Selected));
    }

    #[test]
    fn w52_beta_locale_keeps_truth_and_reveals_the_leading_radio() {
        use super::{BetaVersionStatus::*, beta_display_description, beta_expanded_layout,
            beta_has_hard_break, beta_leading_target, beta_restore_focus, beta_version_status};
        use super::super::complete_row_clip;
        use crate::bigpicture::focus::{Focus, Place, Scroller};
        use egui::{Color32, FontId, Id, Rect, pos2, vec2};

        let state = beta_version_status;
        assert_eq!(state(("public", 91), "preview", Some(("public", 91)), Some("preview")), Some(CurrentInstalled));
        assert_eq!(state(("preview", 101), "preview", Some(("public", 91)), Some("preview")), Some(Pending));
        assert_eq!(state(("preview", 101), "preview", Some(("preview", 101)), Some("preview")), Some(Installed));
        assert_eq!(state(("preview", 101), "preview", None, Some("preview")), Some(Selected));
        assert_eq!(state(("other", 48), "preview", Some(("public", 91)), Some("preview")), None);

        let raw = "Court\r\nУточнение\r第二行\nVersión nueva";
        let description = beta_display_description(raw);
        assert_eq!(description, "Court\nУточнение\n第二行\nVersión nueva");
        assert!(beta_expanded_layout(None, false, beta_has_hard_break("preview", raw),
            50.0, 75.0, 150.0));
        assert!(!beta_expanded_layout(None, false, beta_has_hard_break("preview", "Court"),
            50.0, 75.0, 150.0));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let tab = Id::new("beta-fixture-tab");
        let opener = Id::new("beta-fixture-old-opener");
        let option = Id::new("beta-fixture-option");
        for scale in [1.0, 1.5] {
            let viewport = Rect::from_min_size(pos2(10.0, 20.0), vec2(220.0, 110.0 * scale));
            let input = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                let mut job = egui::text::LayoutJob::simple(description.to_string(),
                    FontId::proportional(15.0 * scale), Color32::WHITE, 110.0);
                job.wrap.break_anywhere = true;
                let text = ui.painter().layout_job(job);
                assert!(text.rows.len() >= 4 && !text.elided);
                let row = Rect::from_min_size(pos2(10.0, 400.0),
                    vec2(220.0, text.size().y + 48.0 * scale));
                let target = beta_leading_target(row, 54.0 * scale);
                assert!(!complete_row_clip(target, viewport));

                let mut focus = Focus::default();
                focus.begin(ui, None, true);
                focus.current = Some(tab);
                let (mut pending, mut preferred) = (Some(option), Some(tab));
                beta_restore_focus(&mut pending, opener, &mut preferred, &mut focus);
                assert_eq!((pending, focus.current), (Some(option), Some(tab)));
                beta_restore_focus(&mut pending, option, &mut preferred, &mut focus);
                assert_eq!((pending, preferred, focus.current), (None, Some(option), Some(option)));
                assert!(focus.moved && !focus.by_pointer);
                assert!(!focus.item(ui, option, target, viewport, Place::Page).activated);

                let mut scroll = Scroller::default();
                scroll.reveal(target.top() - viewport.top(), target.bottom() - viewport.top(),
                    viewport.height(), 8.0 * scale);
                assert!(scroll.target > 0.0);
                let offset = vec2(0.0, -scroll.target);
                assert!(complete_row_clip(target.translate(offset), viewport));
                assert!(!complete_row_clip(row.translate(offset), viewport));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w200_update_cards_reserve_help_and_full_hit_height_without_overlap() {
        for u in [0.75, 1.0, 1.42, 1.9] {
            let a = super::WideBody { top: 0.0, unit: u };
            let (y0, h0, bottom0) = a.selector(a.first(), false);
            let next = bottom0 + 28.0 * u;
            let (y1, h1, bottom1) = a.selector(next, true);
            assert!(h0 >= 44.0 && h1 == h0 && y0 + h0 < bottom0 && bottom0 < next);
            assert!(y1 - next > y0 - a.first() && y1 + h1 < bottom1);
        }
    }

    #[test]
    fn w13_update_metadata_and_inherited_source_keep_reference_spacing() {
        for unit in [0.75, 1.0, 1.42, 1.9] {
            let form = super::WideBody { top: 0.0, unit };
            let (_, height, _) = form.selector(20.0, true);
            let (value, source) = form.selector_value_centers(height * 0.5, true);
            assert!(value > 0.0 && value < source.unwrap() && source.unwrap() < height);
            assert_eq!(form.selector_value_centers(height * 0.5, false), (height * 0.5, None));
            assert_eq!(form.update_metadata_pitch(), 24.0 * unit);
        }
    }

    #[test]
    fn w44_beta_overlay_and_result_reveal_are_owned_by_actual_viewport() {
        use egui::{Rect, pos2, vec2};
        use super::WideBody;
        for scale in [1.0, 1.5, 1.8] {
            let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,720.0));
            let body = Rect::from_min_max(pos2(210.0,42.0*scale),pos2(1280.0,720.0-42.0*scale));
            let field = Rect::from_min_size(pos2(255.0,body.bottom()-70.0*scale),vec2(300.0,40.0*scale));
            assert_eq!(WideBody::beta_overlay_bounds(screen,screen,body,field),Some(screen));
            let cut = field.translate(vec2(0.0,50.0*scale));
            assert_eq!(WideBody::beta_overlay_bounds(screen,screen,body,cut),None);
            let narrower = screen.shrink(8.0);
            assert_eq!(WideBody::beta_overlay_bounds(screen,narrower,body,field),Some(narrower));
            let note = Rect::from_min_size(pos2(field.left(),field.bottom()+68.0*scale),vec2(300.0,65.0*scale));
            let (a,b,h) = WideBody::beta_result_reveal(field,note,body,380.0).unwrap();
            assert!((a-(field.top()-body.top()+380.0)).abs()<0.01);
            assert!((b-a-(note.bottom()-field.top())).abs()<0.01);
            assert_eq!(h,body.height());
            assert!(WideBody::beta_result_reveal(field,note,body,f32::NAN).is_none());
        }
    }

    #[test]
    fn m29yn_beta_result_bounds_extends_reveal_to_granted_rows_across_scales() {
        use crate::bigpicture::focus::Scroller;
        use egui::{Rect, pos2, vec2};
        use super::WideBody;

        assert!(WideBody::beta_result_bounds([Rect::NOTHING]).is_none());
        for scale in [1.0_f32, 1.42, 1.5] {
            let body = Rect::from_min_size(pos2(308.0 * scale, 40.0 * scale), vec2(960.0 * scale, 520.0 * scale));
            let field = Rect::from_min_size(pos2(body.left(), body.bottom() - 95.0 * scale), vec2(780.0 * scale, 40.0 * scale));
            let status = Rect::from_min_size(pos2(body.left(), field.bottom() + 14.0 * scale), vec2(960.0 * scale, 22.0 * scale));
            let notice = Rect::from_min_size(pos2(body.left(), status.bottom() + 6.0 * scale), vec2(960.0 * scale, 26.0 * scale));
            let row1 = Rect::from_min_size(pos2(body.left(), notice.bottom() + 6.0 * scale), vec2(960.0 * scale, 36.0 * scale));
            let row2 = Rect::from_min_size(pos2(body.left(), row1.bottom() + 4.0 * scale), vec2(960.0 * scale, 36.0 * scale));
            assert!(row2.bottom() > body.bottom(), "granted list starts clipped below viewport");

            let bounds = WideBody::beta_result_bounds([status, notice, row1, row2]).unwrap();
            assert!((bounds.top() - status.top()).abs() < 0.01);
            assert!((bounds.bottom() - row2.bottom()).abs() < 0.01);

            let (start, end, view) = WideBody::beta_result_reveal(field, bounds, body, 0.0).unwrap();
            let mut sc = Scroller::default();
            sc.reveal(start, end, view, 0.0);
            // Host follow-up on focused field with margin 0.0 must preserve the reveal.
            sc.reveal(field.top() - body.top(), field.bottom() - body.top(), view, 0.0);
            sc.clamp(row2.bottom() - body.top() + 36.0 * scale, view);
            let shift = vec2(0.0, -sc.target);
            for rect in [field, status, notice, row1, row2] {
                assert!(body.expand(0.5).contains_rect(rect.translate(shift)),
                    "scale={scale} rect={rect:?} shifted={:?} body={body:?}", rect.translate(shift));
            }
        }
    }

    #[test]
    fn w194_gap13_gate_requires_verified_normal_interface_wide_screen_and_body_room() {
        let detect = |screen, body, s, ppp, interface| RailProfile::for_view(screen, body, s, ppp, interface);
        let screen = [1920.0, 1080.0];
        let body = [1920.0, 930.0];
        assert_eq!(detect(screen, body, 1.42, 1.0, Some(false)), OdinWide);
        assert_eq!(detect(screen, body, 1.8, 1.0, Some(false)), OdinWide);
        assert_eq!(detect([1353.0, 761.0], [1353.0, 680.0], 1.0, 1.42, Some(false)), OdinWide);
        assert_eq!(detect([960.0, 540.0], [960.0, 465.0], 0.71, 2.0, Some(false)), OdinWide);
        assert_eq!(detect([960.0, 540.0], [960.0, 465.0], 1.0, 2.0, Some(false)), OdinWide);
        assert_eq!(detect([2560.0,1080.0],body,1.8,1.0,Some(false)), OdinWide);
        assert_eq!(detect(screen,[900.0,450.0],1.0,1.0,Some(false)), OdinWide);
        for interface in [None, Some(true)] {
            assert_eq!(detect(screen, body, 1.8, 1.0, interface), Existing);
        }
        for (screen, body, s, ppp) in [
            ([1080.0, 1920.0], body, 1.8, 1.0),
            (screen, [700.0, 450.0], 1.0, 1.0), (screen, [1920.0, 480.0], 1.8, 1.0),
            (screen, body, f32::NAN, 1.0), (screen, body, 1.8, 0.0),
        ] {
            assert_eq!(detect(screen, body, s, ppp, Some(false)), Existing);
        }
    }

    #[test]
    fn w194_gap13_selection_scales_only_the_label_and_retains_existing_text_layout() {
        for s in [1.0, 1.42, 1.5, 1.9] {
            let (base_inset, normal) = OdinWide.label(false, s, 20.0);
            let (inset, selected) = OdinWide.label(true, s, 20.0);
            assert!(inset < base_inset && selected > normal && selected < 1.15);
            assert_eq!(Existing.label(false, s, 20.0), Existing.label(true, s, 20.0));
            assert_eq!(Existing.label(true, s, 20.0), (20.0, 1.0));
        }
        let (sel_x, sel_em) = OdinWide.label(true, 1.42, 20.0);
        let (idle_x, idle_em) = OdinWide.label(false, 1.42, 20.0);
        assert!((sel_x - 42.6).abs() < 0.05 && (sel_em - 1.10).abs() < 0.001);
        assert!((idle_x - 46.15).abs() < 0.05 && (idle_em - 1.0).abs() < 0.001);
    }

    #[test]
    fn w194_gap13_optional_tabs_overflow_without_changing_pitch_or_minimum_hit_size() {
        let pitch = OdinWide.row_height(812.0, 9, 1.9, 44.0);
        assert!((pitch - 79.8).abs() < 0.001);
        assert_eq!(OdinWide.row_height(812.0, 11, 1.9, 44.0), pitch);
        assert!(pitch * 11.0 > 812.0);
        assert!(Existing.row_height(812.0, 11, 1.9, 44.0) < pitch);
        assert_eq!(Existing.row_height(125.0, 11, 1.9, 44.0), 44.0);
        assert_eq!(OdinWide.row_height(125.0, 11, 0.8, 44.0), 44.0);
    }

    #[test]
    fn single_142_scale_rail_pitch_holds_across_fractional_and_hidpi_densities() {
        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let s = 1.42 / ppp;
            let floor = 44.0 / ppp;
            let pitch = OdinWide.row_height(913.8 / ppp, 9, s, floor);
            assert!((pitch * ppp - 59.64).abs() < 0.02, "ppp={ppp} pitch_px={}", pitch * ppp);
            assert!(pitch * ppp >= 44.0);
        }
        // Existing profile retains legacy 48pt preferred target for AuroraDefault / compact callers.
        assert_eq!(Existing.row_height(900.0, 9, 1.0, 44.0), 48.0);
    }

    #[test]
    fn w91_wide_body_card_metrics_match_tb1d2_goldens_at_142_scale() {
        let body = super::WideBody { top: 40.0 * 1.42, unit: 1.42 };
        assert!((body.card_gap() - 8.52).abs() < 0.02);
        assert!((body.single_card_height(44.0) - 65.32).abs() < 0.02);
        assert!((body.detail_card_height(44.0) - 90.88).abs() < 0.02);
        assert!((body.subheading_height() - 51.12).abs() < 0.02);
        // Hit-target floor still wins at compact scales.
        let compact = super::WideBody { top: 0.0, unit: 0.5 };
        assert_eq!(compact.single_card_height(44.0), 44.0);
        assert_eq!(compact.detail_card_height(44.0), 44.0);
    }
    #[test]
    fn w53_m49c_rail_reflow_keeps_selected_row_and_caption_out_of_content() {
        use super::super::{
            GamePropertiesTab, PropertiesRailScroll, complete_row_clip, compute_properties_layout,
            visible_property_tabs_for_capabilities,
        };
        use crate::bigpicture::paint::{MIN_HIT_TARGET_PX, layout_line};
        use egui::{Color32, FontId, Rect, pos2, vec2};

        // A persistent rail switches layouts while the same customization tab is
        // selected; DLC and Workshop are before it, so its numeric index changes.
        let tab = GamePropertiesTab::Customization;
        for caption in [
            "Customization • a deliberately long localized caption".repeat(6),
            "自定义｜故意加长的本地化选项标题".repeat(12),
        ] {
            let ctx = egui::Context::default();
            let mut scroll = PropertiesRailScroll::default();
            let mut previous = None;
            for (width, height, scale, capabilities, expected, count) in [
                (1240.0, 533.0, 1.0, true, OdinWide, 11),
                (620.0, 366.0, 1.42, false, Existing, 9),
                (560.0, 322.0, 1.5, false, Existing, 9),
                (1240.0, 533.0, 1.0, true, OdinWide, 11),
            ] {
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
                let body = screen.shrink2(vec2(0.0, 40.0 * scale));
                let raster = compute_properties_layout(body, scale);
                let tabs = visible_property_tabs_for_capabilities(capabilities, capabilities, false);
                let anchor = tabs.iter().position(|choice| *choice == tab).expect("retained tab");
                assert_eq!(tabs.len(), count);
                assert_eq!(anchor, count - 1);
                assert_eq!(tabs[anchor].id(), tab.id());
                if let Some((old_index, old_count)) = previous {
                    assert_eq!(old_index == anchor, old_count == count);
                }
                previous = Some((anchor, count));

                let profile = RailProfile::for_view(screen.size().into(), body.size().into(),
                    scale, 1.0, Some(false));
                assert_eq!(profile, expected);
                let rows_top = raster.nav_rect.top() + 52.0 * scale;
                let bottom = profile.rows_bottom(rows_top, raster.nav_rect.bottom(),
                    scale, MIN_HIT_TARGET_PX);
                let rows = Rect::from_min_max(pos2(raster.nav_rect.left(), rows_top),
                    pos2(raster.nav_rect.right(), bottom));
                let pitch = profile.row_height(rows.height(), count, scale, MIN_HIT_TARGET_PX);
                let offset = scroll.update(anchor, count, pitch, rows.height(), 0.0);
                let row = |index: usize| Rect::from_min_size(
                    pos2(rows.left(), rows_top + (index as f32 * pitch - offset)),
                    vec2(rows.width(), pitch),
                );
                let selected = row(anchor);
                let other = row(anchor - 1);
                assert!(offset > 0.0 && pitch >= MIN_HIT_TARGET_PX);
                assert!(complete_row_clip(selected, rows));
                assert!(selected.top() >= rows_top && selected.right() <= raster.content_rect.left());
                assert!((selected.top() - other.bottom()).abs() < 0.001);
                let clipped = Rect::from_min_max(rows.min, pos2(rows.right(), selected.bottom() - 2.0));
                assert!(!complete_row_clip(selected, clipped), "partial label row is not a hit target");

                let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    let pad_x = ((if expected == OdinWide { 31.0 } else { 26.0 }) * scale)
                        .min(raster.nav_rect.width() * 0.25);
                    let (leading, em) = profile.label(true, scale, pad_x);
                    let leading = leading.min(selected.width() * 0.25);
                    let available = (selected.width() - leading - pad_x).max(1.0);
                    let painter = ui.painter().with_clip_rect(rows);
                    let galley = layout_line(&painter, &caption, FontId::proportional(16.0 * scale * em),
                        Color32::WHITE, available);
                    assert!(galley.elided && galley.rows.len() == 1 && galley.size().x > 0.0);
                    let text = Rect::from_min_size(
                        pos2(selected.left() + leading, selected.center().y - galley.size().y / 2.0),
                        galley.size(),
                    );
                    assert!(selected.contains_rect(text));
                    assert!(text.right() <= raster.content_rect.left() - pad_x + 0.001);
                    painter.galley(text.min - galley.rect.min.to_vec2(), galley, Color32::WHITE);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.elided && t.galley.text() == caption
                        && shape.clip_rect == rows)));
            }
        }
    }


    #[test]
    fn m50p_rail_capability_context_reveals_same_index_and_preserves_wheel_only() {
        use super::super::{GamePropertiesTab, PropertiesRailScroll, visible_property_tabs_for_capabilities};
        let visible = |offset: f32, index: usize, pitch: f32, height: f32| {
            let top = index as f32 * pitch - offset;
            top >= -0.001 && top + pitch <= height + 0.001
        };
        for profile in [Existing, OdinWide] {
            for scale in [1.0, 1.42, 1.5] {
                let height = 132.0;
                let installed = GamePropertiesTab::InstalledFiles;
                let first = visible_property_tabs_for_capabilities(true, true, true);
                let second = visible_property_tabs_for_capabilities(true, true, false);
                let index = first.iter().position(|&tab| tab == installed).unwrap();
                assert_eq!(second[index], installed);
                assert_eq!(first.len(), second.len() + 1);
                let pitch = profile.row_height(height, first.len(), scale, 44.0);
                assert_eq!(pitch, profile.row_height(height, second.len(), scale, 44.0));
                let mut scroll = PropertiesRailScroll::default();
                assert!(visible(scroll.update_tabs(index, first, pitch, height, 0.0), index, pitch, height));
                let off = scroll.update_tabs(index, first, pitch, height, -400.0);
                assert!(!visible(off, index, pitch, height));
                assert_eq!(scroll.update_tabs(index, first, pitch, height, 0.0), off);
                let reveal = scroll.update_tabs(index, second, pitch, height, -400.0);
                assert!(visible(reveal, index, pitch, height));
                let off = scroll.update_tabs(index, second, pitch, height, -400.0);
                assert!(!visible(off, index, pitch, height));
                assert_eq!(scroll.update_tabs(index, second, pitch, height, 0.0), off);
                assert!(visible(scroll.update_tabs(index, first, pitch, height, 0.0), index, pitch, height));
            }
        }
    }

    #[test]
    fn m50p_rail_same_count_replacement_and_resize_reveal_without_recentering() {
        use super::super::{GamePropertiesTab, PropertiesRailScroll, visible_property_tabs_for_capabilities};
        let a = visible_property_tabs_for_capabilities(true, false, false);
        let b = visible_property_tabs_for_capabilities(false, true, false);
        assert_eq!(a.len(), b.len());
        let old = a.iter().position(|&tab| tab == GamePropertiesTab::Dlc).unwrap();
        assert_eq!(b[old], GamePropertiesTab::Workshop);
        let pitch = OdinWide.row_height(132.0, a.len(), 1.0, 44.0);
        let height = 132.0;
        let mut scroll = PropertiesRailScroll::default();
        let top = old as f32 * pitch;
        let shown = |offset: f32, h: f32| offset <= top + 0.001 && top + pitch <= offset + h + 0.001;
        let start = scroll.update_tabs(old, a, pitch, height, 0.0);
        assert!(shown(start, height));
        let off = scroll.update_tabs(old, a, pitch, height, 300.0);
        assert!(!shown(off, height));
        let replacement = scroll.update_tabs(old, b, pitch, height, 300.0);
        assert!(shown(replacement, height));
        let off = scroll.update_tabs(old, b, pitch, height, 300.0);
        assert!(!shown(off, height));
        let resized = scroll.update_tabs(old, b, pitch, height - pitch, 300.0);
        assert!(shown(resized, height - pitch));

        // Adjacent app rail states are independent just as the real app-ID
        // keyed egui temporary storage is: returning A does not inherit B's offset.
        let mut other = PropertiesRailScroll::default();
        assert_eq!(other.update_tabs(0, b, pitch, height, 0.0), 0.0);
        assert_eq!(scroll.update_tabs(old, b, pitch, height - pitch, 0.0), resized);
    }

    #[test]
    fn m54d_scoped_rail_reopens_on_general_without_snapping_idle_wheel() {
        use super::super::{
            GamePropertiesTab, PropertiesRailScroll, PropertiesRailVisit,
            visible_property_tabs_for_capabilities,
        };
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let tabs = visible_property_tabs_for_capabilities(true, true, true);
        let pitch = OdinWide.row_height(132., tabs.len(), 1., 44.);
        let a = PropertiesRailVisit { owner: 7, login: 2, connection: 3, visit: 10,
            arrived: 1_f64.to_bits(), viewport: egui::ViewportId::ROOT };
        let b = PropertiesRailVisit { visit: 11, arrived: 2_f64.to_bits(), ..a };
        let reopened = PropertiesRailVisit { visit: 12, arrived: 3_f64.to_bits(), ..a };
        let relogin = PropertiesRailVisit { owner: 8, login: 3, connection: 4, ..reopened };
        let mut frame = |app, scope, tab, wheel, expected| {
            let mut result = (-1.0, false);
            let anchor = tabs.iter().position(|&t| t == tab).unwrap();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let key = ui.make_persistent_id(("sp-properties-rail-scroll", app));
                result = ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<PropertiesRailScroll>(key)
                    .update_visit(Some(scope), anchor, tabs, pitch, 132., wheel));
            });
            textures.finish(&mut out);
            assert_eq!(result, expected);
        };
        let general = GamePropertiesTab::General;
        let tail = GamePropertiesTab::Feedback;
        frame(42_u32, a, general, 0., (0., true));
        frame(42, a, general, -200., (200., false));
        frame(42, a, general, 0., (200., false));
        frame(43, b, general, 0., (0., true));
        frame(42, reopened, general, -200., (0., true)); // same-app stale wheel cannot hide arrival
        frame(42, reopened, general, -200., (200., false));
        frame(42, reopened, general, 0., (200., false));
        frame(42, relogin, general, 0., (0., true)); // same physical app and row, different owner
        let tail_end = (tabs.len() as f32 * pitch - 132.).max(0.);
        frame(42, relogin, tail, 500., (tail_end, false)); // controller changes anchor; wheel loses
        frame(42, relogin, tail, 100., (tail_end - 100., false));
        frame(42, relogin, tail, 0., (tail_end - 100., false));
        frame(42, PropertiesRailVisit { connection: 5, ..relogin }, tail, 300., (tail_end, true));
    }

    #[test]
    fn m54d_real_rail_reentry_fences_press_and_dropped_capability() {
        use super::super::{
            GamePropertiesTab, PropertiesRailScroll, PropertiesRailVisit, PropertyLanguageAccess,
            compute_properties_layout, paint_properties_left_rail_scoped,
            reconcile_property_focus, visible_property_tabs_for_capabilities,
        };
        use crate::bigpicture::focus::Focus;
        use egui::{Id, Rect, pos2, vec2};
        let screen = Rect::from_min_size(pos2(0.,0.), vec2(900.,400.));
        let layout = compute_properties_layout(Rect::from_min_max(pos2(0.,22.),pos2(900.,378.)),1.);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let a = PropertiesRailVisit { owner: 7, login: 2, connection: 3, visit: 10,
            arrived: 1_f64.to_bits(), viewport: egui::ViewportId::ROOT };
        let b = PropertiesRailVisit { visit: 11, arrived: 2_f64.to_bits(), ..a };
        let new_a = PropertiesRailVisit { visit: 12, arrived: 3_f64.to_bits(), ..a };
        let another_owner = PropertiesRailVisit { owner: 8, login: 3, ..new_a };
        let mut focus = Focus::default();
        let mut frame = |focus: &mut Focus, app_id: u32, visit: PropertiesRailVisit, tab: GamePropertiesTab, caps: bool, press: bool, wheel: f32| {
            let mut observed = None;
            let mut active = tab;
            let tabs = visible_property_tabs_for_capabilities(caps, caps, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events: vec![egui::Event::PointerMoved(layout.nav_rect.center())],
                ..Default::default()
            }, |ui| {
                focus.current = Some(tab.id());
                focus.begin(ui, None, press);
                ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = wheel);
                let rebased = reconcile_property_focus(focus, &mut active, tabs,
                    Id::unique(("bp-manage-language",app_id)),PropertyLanguageAccess::Hidden);
                let selected = paint_properties_left_rail_scoped(ui,focus,layout,(app_id,"Fixture"),active,
                    tabs,false,(1.,1.),Existing,Some(visit));
                let key = ui.make_persistent_id(("sp-properties-rail-scroll",app_id));
                let offset = ui.ctx().data(|d| d.get_temp::<PropertiesRailScroll>(key).unwrap().offset);
                assert_eq!(focus.exists(GamePropertiesTab::Dlc.id()),caps);
                assert!(!focus.exists(GamePropertiesTab::Shortcut.id()));
                observed = Some((offset,selected,rebased,active,focus.take_press()));
                focus.end(&[GamePropertiesTab::General.id()], GamePropertiesTab::General.id());
            });
            textures.finish(&mut out);
            observed.unwrap()
        };
        let g = GamePropertiesTab::General;
        assert_eq!(frame(&mut focus,42,a,g,true,false,0.).0,0.);
        assert!(frame(&mut focus,42,a,g,true,false,-96.).0>0.);
        assert!(frame(&mut focus,42,a,g,true,false,0.).0>0.);
        assert_eq!(frame(&mut focus,43,b,g,true,false,0.).0,0.);
        let arrival = frame(&mut focus,42,new_a,g,true,true,-96.);
        assert_eq!((arrival.0,arrival.1,arrival.4),(0.,None,false),"opener A is retired on the fresh visit");
        let selected = frame(&mut focus,42,new_a,GamePropertiesTab::Dlc,true,false,0.);
        assert!(selected.0 > 0.);
        let gone = frame(&mut focus,42,new_a,GamePropertiesTab::Dlc,false,true,0.);
        assert!(gone.2 && gone.3==g && gone.0==0. && gone.1.is_none() && !gone.4);
        let switched = frame(&mut focus,42,another_owner,g,false,true,-96.);
        assert_eq!((switched.0,switched.1,switched.4),(0.,None,false));
    }

    #[test]
    fn m54d_rail_old_pointer_cannot_release_into_same_rect_after_relogin() {
        use super::super::{GamePropertiesTab, PropertiesRailVisit, compute_properties_layout,
            paint_properties_left_rail_scoped, visible_property_tabs_for_capabilities};
        use crate::bigpicture::focus::Focus;
        use egui::{Rect, pos2, vec2, Event, Modifiers, PointerButton};
        let screen = Rect::from_min_size(pos2(0.,0.),vec2(1280.,720.));
        let layout=compute_properties_layout(Rect::from_min_max(pos2(0.,40.),pos2(1280.,680.)),1.);
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=crate::test_textures::FrameTextures::default();
        let a=PropertiesRailVisit{owner:7,login:2,connection:3,visit:10,
            arrived:1_f64.to_bits(),viewport:egui::ViewportId::ROOT};
        let b=PropertiesRailVisit{owner:8,login:3,connection:4,..a};
        let general=GamePropertiesTab::General; let target=GamePropertiesTab::Controller;
        let tabs=visible_property_tabs_for_capabilities(true,true,false);
        let mut focus=Focus::default();
        let mut tick=0_u32;
        let mut frame=|scope,events: Vec<Event>| {
            tick+=1;
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(tick as f64/60.),
                events,..Default::default()},|ui|{
                focus.current=Some(general.id());
                focus.begin(ui,None,false);
                let selected=paint_properties_left_rail_scoped(ui,&mut focus,layout,(42,"Fixture"),general,
                    tabs,false,(1.,1.),Existing,Some(scope));
                let rect=ui.ctx().read_response(target.id()).unwrap().interact_rect;
                result=Some((selected,rect));
                focus.end(&[general.id()],general.id());
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        let (_,rect)=frame(a,vec![]);
        assert_eq!(frame(a,vec![]).1,rect);
        let pos=rect.center();
        let edge=|pressed|vec![Event::PointerMoved(pos),Event::PointerButton{pos,button:PointerButton::Primary,
            pressed,modifiers:Modifiers::NONE}];
        assert_eq!(frame(a,edge(true)).0,None);
        assert_eq!(frame(b,edge(false)),(None,rect),"old down must not activate current owner's identical row");
        assert_eq!(frame(b,vec![]).0,None);
        assert_eq!(frame(b,edge(true)).0,None);
        assert_eq!(frame(b,edge(false)).0,Some(target),"fresh same-owner click remains valid");
    }

    #[test]
    fn m57g_visible_rail_focus_after_capability_and_title_change_at_150_percent() {
        use super::super::{
            GamePropertiesTab, PropertiesRailVisit, PropertyLanguageAccess,
            compute_properties_layout, paint_properties_left_rail_scoped,
            reconcile_property_focus, visible_property_tabs_for_capabilities,
        };
        use crate::bigpicture::{focus::Focus, steam_skin::SpPalette};
        use egui::{Id, RawInput, Rect, Shape, ViewportId, pos2, vec2};

        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut active = GamePropertiesTab::Workshop;
        let visit = PropertiesRailVisit {
            owner: 7, login: 2, connection: 3, visit: 1,
            arrived: 1_f64.to_bits(), viewport: ViewportId::ROOT,
        };
        let (app, language) = (42, Id::unique(("bp-manage-language", 42_u32)));
        let old = "Original old title ".repeat(20);
        let new = "Replacement fixture title with room to clip ".repeat(20);
        let mut frame = |focus: &mut Focus, active: &mut GamePropertiesTab, title: &str,
                         (dlc, workshop): (bool, bool), scale, width, height,
                         current, press| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
            let layout = compute_properties_layout(screen.shrink2(vec2(0.0, 40.0 * scale)), scale);
            let mut raw = RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.42);
            let mut evidence = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let tabs = visible_property_tabs_for_capabilities(dlc, workshop, false);
                focus.current = Some(current);
                focus.begin(ui, None, press);
                let rebased = reconcile_property_focus(
                    focus, active, tabs, language, PropertyLanguageAccess::Hidden,
                );
                let selected = paint_properties_left_rail_scoped(
                    ui, focus, layout, (app, title), *active, tabs, false,
                    (scale, scale), Existing, Some(visit),
                );
                if let Some(tab) = selected {
                    *active = tab;
                }
                let current = focus.current.expect("live rail focus");
                let rect = ctx.read_response(current).expect("focused row registered this frame").interact_rect;
                assert!(rect.is_positive() && layout.nav_rect.contains_rect(rect));
                assert!((rect.height() - 44.0).abs() < 0.01 || rect.height() > 44.0);
                assert_eq!(focus.exists(GamePropertiesTab::Dlc.id()), dlc);
                assert_eq!(focus.exists(GamePropertiesTab::Workshop.id()), workshop);
                assert!(!focus.exists(GamePropertiesTab::Shortcut.id()));
                evidence = Some((rebased, selected, current, rect, focus.take_press()));
                focus.end(&[GamePropertiesTab::General.id()], active.id());
            });
            textures.finish(&mut out);
            let (rebased, selected, current, rect, pending) = evidence.unwrap();
            let (title_clip, title_shape) = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(text) if text.galley.text() == title => Some((s.clip_rect, text)),
                _ => None,
            }).expect("current title painter");
            assert!(title_shape.galley.elided && title_shape.galley.rows.len() == 1);
            assert_eq!(title_clip.right(), layout.content_rect.left());
            assert!(title_shape.pos.y + title_shape.galley.size().y <= rect.top());
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.text() == (if title == old { &new } else { &old }))));
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                if r.fill == SpPalette::BLUE_8 && r.rect.top() == rect.top()
                && (r.rect.bottom() - rect.bottom()).abs() < 0.01
                && s.clip_rect.contains_rect(r.rect))), "visible active rail marker");
            (rebased, selected, current, pending)
        };

        let general = GamePropertiesTab::General;
        let workshop = GamePropertiesTab::Workshop;
        let compatibility = GamePropertiesTab::Compatibility;
        assert_eq!(
            frame(&mut focus, &mut active, &old, (false, true), 1.0, 1020.0, 485.0,
                workshop.id(), false),
            (false, None, workshop.id(), false),
        );
        // Same-size membership swaps Workshop for DLC. The hidden row's A
        // cannot enter that replacement or the visible General page.
        assert_eq!(
            frame(&mut focus, &mut active, &new, (true, false), 1.5, 610.0, 350.0,
                workshop.id(), true),
            (true, None, general.id(), false),
        );
        assert_eq!(active, general);
        // An unavailable General language control is independent of rail
        // membership: it must not donate its A to the still-present rail.
        assert_eq!(
            frame(&mut focus, &mut active, &new, (true, false), 1.5, 610.0, 350.0,
                language, true),
            (true, None, general.id(), false),
        );
        active = compatibility;
        assert_eq!(
            frame(&mut focus, &mut active, &new, (true, false), 1.5, 610.0, 350.0,
                compatibility.id(), true),
            (false, Some(compatibility), compatibility.id(), false),
            "fresh A remains valid on the fully visible live row",
        );
    }


    #[test]
    fn m57g_cloud_scope_loss_drains_held_release_before_live_focus_can_rearm() {
        use super::super::general_cloud_switch_ready;
        use egui::{Event, Id, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 350.0));
        let row = Rect::from_min_size(pos2(150.0, 80.0), vec2(280.0, 68.0));
        let id = Id::unique("m57g-synthetic-cloud-control");
        let stamp = Id::unique(("m57g-cloud-visit", 42_u32, 1_u64));
        let edge = |pressed| Event::PointerButton {
            pos: row.center(), button: PointerButton::Primary, pressed,
            modifiers: Modifiers::NONE,
        };
        let mut frame = |scope, events| {
            let mut ready = false;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                ready = general_cloud_switch_ready(ui, id, row, clip, scope);
            });
            textures.finish(&mut out);
            ready
        };
        assert!(!frame(Some(stamp), vec![]));
        assert!(frame(Some(stamp), vec![]));
        // Sync/disconnection removes the live scope while contact is down.
        // Even an identical later receipt cannot borrow the old registration.
        assert!(!frame(None, vec![edge(true)]));
        assert!(!frame(Some(stamp), vec![]));
        assert!(!frame(Some(stamp), vec![edge(false)]));
        assert!(frame(Some(stamp), vec![]), "neutral current-scope paint re-arms");
        assert!(!frame(None, vec![]));
        assert!(!frame(Some(stamp), vec![]), "no carried visual lease after leaving");
    }

}
