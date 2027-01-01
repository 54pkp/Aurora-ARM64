// Shared pure scalar/cluster caret math for live OSK and both chrome paint roots.
use egui::Pos2;

/// Position only, tied to exact text; never carries preedit, review, input or send authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivityCursor {
    revision: egui::Id,
    pub(crate) caret: usize,
    pub(crate) anchor: Option<usize>,
    pub(crate) all: bool,
}

impl ActivityCursor {
    pub(crate) fn capture(text: &str, caret: usize, anchor: Option<usize>, all: bool) -> Self {
        let caret = osk_snap_caret(text, caret);
        let anchor = anchor.map(|i| osk_snap_caret(text, i)).filter(|&i| i != caret);
        Self { revision: egui::Id::new(text), caret, anchor, all: all && !text.is_empty() }
    }
    pub(crate) fn current(self, text: &str) -> bool { self.revision == egui::Id::new(text) }
}

// Keep the public cursor in scalar coordinates (egui/owner contracts), but
// treat common composed clusters as indivisible. Full UAX #29 needs a direct
// Unicode segmentation dependency; this patch intentionally changes no manifest.
pub(crate) fn osk_cluster_spans(text: &str) -> Vec<(usize, usize)> {
    fn extend(c: char) -> bool {
        matches!(c as u32,
            0x0300..=0x036f | 0x0483..=0x0489 | 0x0591..=0x05bd | 0x05bf |
            0x05c1..=0x05c2 | 0x05c4..=0x05c5 | 0x0610..=0x061a |
            0x064b..=0x065f | 0x0670 | 0x06d6..=0x06ed |
            0x08ca..=0x08e1 | 0x08e3..=0x08ff |
            0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff |
            // East Asian tone marks and combining kana voicing, including halfwidth.
            0x302a..=0x302f | 0x3099..=0x309a | 0xff9e..=0xff9f |
            0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0x1f3fb..=0x1f3ff |
            0xe0020..=0xe007f | 0xe0100..=0xe01ef)
    }
    fn regional(c: char) -> bool { matches!(c as u32, 0x1f1e6..=0x1f1ff) }
    // Retain the existing common pictograph coverage, including the two
    // newer head-shake sequence arrows (U+2194/U+2195). RI and modifiers
    // have their own rules, and are not standalone pictograph prefixes.
    fn pictographic(c: char) -> bool {
        !extend(c) && !regional(c)
            && matches!(c as u32, 0x2194..=0x2195 | 0x2300..=0x27ff | 0x2b1b..=0x2b1c | 0x1f000..=0x1faff)
    }
    let mut spans = Vec::new();
    let mut start = 0;
    let mut count = 0;
    let mut prior: Option<char> = None;
    let mut ri = 0usize;
    // GB11 shape for the supported subset: pictograph Extend* ZWJ
    // pictograph. The joiner alone is not proof of a pictographic prefix.
    // A+ZWJ+emoji must not eat the ordinary A when deleting the emoji.
    let mut pictograph_prefix = false;
    let mut pictograph_zwj = false;
    for (i, c) in text.chars().enumerate() {
        let joins = prior.is_some_and(|p| {
            (p == '\r' && c == '\n')
                || (!p.is_control() && !c.is_control()
                    && (extend(c) || c == '\u{200d}' || (p == '\u{200d}' && pictograph_zwj && pictographic(c))
                        || (regional(p) && regional(c) && ri % 2 == 1)))
        });
        if i > 0 && !joins {
            spans.push((start, i));
            start = i;
            pictograph_prefix = false;
        }
        if c == '\u{200d}' {
            pictograph_zwj = pictograph_prefix;
            pictograph_prefix = false;
        } else {
            pictograph_zwj = false;
            if !extend(c) {
                pictograph_prefix = pictographic(c);
            }
        }
        ri = if regional(c) { ri + 1 } else { 0 };
        prior = Some(c);
        count = i + 1;
    }
    if count > 0 { spans.push((start, count)); }
    spans
}

pub(crate) fn osk_cluster(text: &str, caret: usize, before: bool) -> Option<(usize, usize)> {
    let caret = caret.min(text.chars().count());
    osk_cluster_spans(text).into_iter().find(|&(start, end)| {
        if before { start < caret && caret <= end } else { start <= caret && caret < end }
    })
}

pub(crate) fn osk_snap_caret(text: &str, caret: usize) -> usize {
    let caret = caret.min(text.chars().count());
    osk_cluster(text, caret, false)
        .filter(|&(start, _)| start < caret).map_or(caret, |(_, end)| end)
}

/// Visual selection bounds only; raw anchor/caret stay owned by the editor.
pub(crate) fn launcher_selection_bounds(
    text: &str, range: std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    let len = text.chars().count();
    let left = range.start.min(range.end).min(len);
    let right = range.start.max(range.end).min(len);
    if left == right {
        return None;
    }
    let start = osk_cluster(text, left, false).map_or(left, |(start, _)| start);
    Some(start..osk_snap_caret(text, right))
}

/// Horizontal placement shared by the single-line painters and their inverses.
/// Use the actual visible text band, rather than the unclipped field width.
/// The caret remains at its real shaped glyph boundary, not a painted clamp
/// that could point to a different insertion position when touched.
pub(crate) fn visible_single_line_origin(nominal_x: f32, caret_x: f32,
    clip: egui::Rect, stroke: f32, trailing_pad: f32) -> f32 {
    if !clip.is_positive() || !clip.is_finite() || !caret_x.is_finite() {
        return nominal_x;
    }
    let margin = (stroke.max(0.0) * 0.5).min(clip.width() * 0.5);
    let left = clip.left() + margin;
    let right = (clip.right() - trailing_pad.max(margin)).max(left);
    nominal_x.min(right - caret_x).max(left - caret_x)
}

/// Invert the live galley positions in the same Unicode scalar coordinate
/// space as the existing OSK editor. A combining/emoji cluster is one stop.
pub(crate) fn launcher_caret_from_paint(
    text: &str, galley: &egui::Galley, origin: Pos2, at: Pos2,
) -> usize {
    let mut rel = at - origin;
    if galley.rows.len() == 1 {
        // Interactive launcher fields can be taller than their painted line.
        // Their caller has already admitted the visible field hit. Galley's
        // multiline drag semantics would map the same column above/below
        // the glyphs to begin/end. Use that row's actual logical baseline
        // band for the horizontal inversion; no scale or DPR conversion.
        rel.y = galley.pos_from_cursor(egui::text::CCursor::new(0)).center().y;
    }
    // The vendored Galley returns a typed Unicode scalar CharIndex, not a byte
    // offset. Convert once at the editor boundary, preserving scalar clamping.
    let scalar = usize::from(galley.cursor_from_pos(rel).index).min(text.chars().count());
    if let Some((start, end)) = osk_cluster(text, scalar, false)
        && start < scalar
    {
        let x = |index| galley.pos_from_cursor(egui::text::CCursor::new(index)).min.x;
        if (rel.x - x(start)).abs() <= (rel.x - x(end)).abs() { start } else { end }
    } else {
        scalar
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m28w_reverse_preview_selection_uses_whole_cjk_and_emoji_stops() {
        let text = "X\u{5c71}\u{302b}\u{1f469}\u{200d}\u{1f680}Y";
        assert_eq!(launcher_selection_bounds(text, 5..2), Some(1..6));
        assert_eq!(launcher_selection_bounds(text, 2..5), Some(1..6));
        assert_eq!(launcher_selection_bounds(text, 4..4), None);
        assert_eq!(launcher_selection_bounds(text, 80..6), Some(6..7));
        assert_eq!(launcher_selection_bounds(text, 80..90), None);
    }

    #[test]
    fn m24s_long_search_replacement_caret_tracks_exact_clipped_galley_at_all_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let text = format!("{}\u{1f469}\u{200d}\u{1f680}\u{4eba}Z", "\u{4f60}\u{597d}".repeat(60));
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let galley = ui.painter().layout_no_wrap(text.clone(),
                    egui::FontId::proportional(18.0 * scale), egui::Color32::WHITE);
                let clip = egui::Rect::from_min_max(egui::pos2(82.0 * scale, 4.0),
                    egui::pos2(220.0 * scale, 60.0 * scale));
                for raw in [0, 1, 61, 121, 122, text.chars().count()] {
                    let scalar = osk_snap_caret(&text, raw);
                    let caret = galley.pos_from_cursor(egui::text::CCursor::new(scalar)).min.x;
                    let stroke = (2.0 * scale).clamp(1.0, 3.0);
                    let origin = egui::pos2(visible_single_line_origin(40.0 * scale, caret,
                        clip, stroke, 4.0 * scale), clip.center().y - galley.size().y * 0.5);
                    let x = origin.x + caret;
                    // A floating-point epsilon is permitted at the stroke edge.
                    assert!(x - stroke * 0.5 >= clip.left() - 0.01);
                    assert!(x + stroke * 0.5 <= clip.right() + 0.01);
                    let picked = launcher_caret_from_paint(&text, &galley, origin,
                        egui::pos2(x, clip.center().y));
                    let picked_x = galley.pos_from_cursor(egui::text::CCursor::new(picked)).min.x;
                    assert!((picked_x - caret).abs() < 0.05,
                        "the actual shaped insertion boundary, not a visual-only clamp");
                    assert_eq!(osk_snap_caret(&text, picked), picked);
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w33_shared_launcher_caret_reads_multibyte_scalar_not_byte_offsets() {
        let context = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = context.run_ui(egui::RawInput::default(), |ui| {
            let text = "\u{00e9}X\u{00f6}Y";
            assert_eq!(text.len(), 6);
            assert_eq!(text.chars().count(), 4);
            let galley = ui.painter().layout_no_wrap(
                text.to_owned(), egui::FontId::proportional(18.0), egui::Color32::WHITE,
            );
            let origin = egui::pos2(-30.0, 17.0);
            let y = origin.y + galley.size().y * 0.5;
            for scalar in 0..=text.chars().count() {
                let x = origin.x + galley.pos_from_cursor(egui::text::CCursor::new(scalar)).min.x;
                let at = egui::pos2(x, y);
                assert_eq!(usize::from(galley.cursor_from_pos(at - origin).index), scalar);
                assert_eq!(launcher_caret_from_paint(text, &galley, origin, at), scalar);
            }
            assert_eq!(launcher_caret_from_paint(text, &galley, origin, egui::pos2(origin.x - 50.0, y)), 0);
            assert_eq!(launcher_caret_from_paint(text, &galley, origin,
                egui::pos2(origin.x + galley.size().x + 50.0, y)), 4);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w37_launcher_touch_projects_to_the_drawn_single_line_at_fractional_scale() {
        let tests = [
            ("\u{4f60}\u{597d}\u{1f469}\u{200d}\u{1f680}Z", [0, 1, 2, 5, 6]),
            ("X\u{0628}\u{08f0}\u{062a}Z", [0, 1, 3, 4, 5]),
        ];
        for (scale, dpr) in [(1.25, 1.0), (1.25, 1.25), (1.5, 1.5), (1.42, 1.42)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(dpr);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                for (text, stops) in tests {
                    let galley = ui.painter().layout_no_wrap(
                        text.to_owned(), egui::FontId::proportional(16.0 * scale), egui::Color32::WHITE,
                    );
                    assert_eq!(galley.rows.len(), 1);
                    let origin = egui::pos2(-29.0 * scale, 72.0);
                    let y = origin.y + galley.size().y * 0.5;
                    for scalar in 0..=text.chars().count() {
                        let x = origin.x + galley.pos_from_cursor(egui::text::CCursor::new(scalar)).min.x;
                        let col = |y| launcher_caret_from_paint(text, &galley, origin, egui::pos2(x, y));
                        let expected = col(y);
                        assert!(stops.contains(&expected));
                        assert_eq!(col(origin.y - 7.0 * scale), expected);
                        assert_eq!(col(origin.y + galley.size().y + 7.0 * scale), expected);
                    }
                }
            });
            textures.finish(&mut output);
        }
        assert_eq!(osk_cluster("X\u{0628}\u{08f0}\u{062a}Z", 2, false), Some((1, 3)));
    }

    #[test]
    fn w33_shared_launcher_caret_keeps_scalar_cluster_stops() {
        let context = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = context.run_ui(egui::RawInput::default(), |ui| {
            for arrow in ['\u{2194}', '\u{2195}'] {
                let text = format!("A\u{301}\u{1f642}\u{200d}{arrow}\u{fe0f}\u{6587}\u{1f1fa}\u{1f1f8}Z");
                let spans = [(0, 2), (2, 6), (6, 7), (7, 9), (9, 10)];
                let stops = [0, 2, 6, 7, 9, 10];
                assert_eq!(osk_cluster_spans(&text), spans);
                for (start, end) in spans {
                    assert_eq!(osk_cluster(&text, start, false), Some((start, end)));
                    assert_eq!(osk_cluster(&text, end, true), Some((start, end)));
                    for inside in start + 1..end {
                        assert_eq!(osk_snap_caret(&text, inside), end);
                    }
                }
                for scale in [1.0, 1.25, 1.42, 1.5] {
                    let galley = ui.painter().layout_no_wrap(
                        text.clone(), egui::FontId::proportional(18.0 * scale), egui::Color32::WHITE,
                    );
                    // Real horizontally scrolled origin; cursor offsets are scalar,
                    // not byte offsets or positions of a separately measured string.
                    let origin = egui::pos2(-40.0 * scale, 12.0);
                    let y = origin.y + galley.size().y * 0.5;
                    for scalar in 0..=text.chars().count() {
                        let x = origin.x + galley.pos_from_cursor(egui::text::CCursor::new(scalar)).min.x;
                        let caret = launcher_caret_from_paint(&text, &galley, origin, egui::pos2(x, y));
                        assert!(stops.contains(&caret), "painted caret split a composed cluster");
                    }
                    assert_eq!(launcher_caret_from_paint(&text, &galley, origin, egui::pos2(origin.x - 50.0, y)), 0);
                    assert_eq!(launcher_caret_from_paint(&text, &galley, origin,
                        egui::pos2(origin.x + galley.size().x + 50.0, y)), text.chars().count());
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_launcher_caret_uses_one_stop_for_east_asian_tone_and_voice_marks() {
        for (base, mark) in [
            ('\u{5c71}', '\u{302a}'),
            ('\u{5c71}', '\u{302b}'),
            ('\u{5c71}', '\u{302c}'),
            ('\u{5c71}', '\u{302d}'),
            ('\u{d55c}', '\u{302e}'),
            ('\u{d55c}', '\u{302f}'),
            ('\u{304b}', '\u{3099}'),
            ('\u{306f}', '\u{309a}'),
            ('\u{ff76}', '\u{ff9e}'),
            ('\u{ff8a}', '\u{ff9f}'),
        ] {
            let text = format!("X{base}{mark}Y");
            assert_eq!(text.chars().count(), 4);
            assert_eq!(osk_cluster_spans(&text), [(0, 1), (1, 3), (3, 4)]);
            // Forward and backward editing share these exact scalar boundaries.
            let (left, right) = osk_cluster(&text, 1, false).unwrap();
            assert_eq!((left, right), (1, 3));
            assert_eq!(osk_cluster(&text, 3, true), Some((left, right)));
            assert_eq!(osk_snap_caret(&text, 2), right);
            let byte = |i| text.char_indices().nth(i).unwrap().0;
            assert_eq!(&text[byte(left)..byte(right)], format!("{base}{mark}"));
        }
    }

    #[test]
    fn w52_scrolled_launcher_caret_never_enters_a_cjk_cluster_across_scales() {
        let prefix = "Long launcher search draft repeated for horizontal scrolling ";
        let start = prefix.chars().count();
        let end = start + 2;
        let text = format!("{prefix}\u{5c71}\u{302b}XYZ");
        let terminal = text.chars().count();
        for (scale, dpr) in [(0.85, 1.0), (1.0, 1.0), (1.25, 1.25), (1.42, 1.42), (1.5, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(dpr);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let galley = ui.painter().layout_no_wrap(
                    text.clone(), egui::FontId::proportional(18.0 * scale), egui::Color32::WHITE,
                );
                assert_eq!(galley.rows.len(), 1);
                let local_x = |i| galley.pos_from_cursor(egui::text::CCursor::new(i)).min.x;
                let field = egui::Rect::from_min_size(
                    egui::pos2(93.0, 41.0), egui::vec2(140.0, 44.0) * scale,
                );
                let origin = egui::pos2(
                    field.right() - 8.0 * scale - local_x(terminal),
                    field.center().y - galley.size().y * 0.5,
                );
                assert!(origin.x < field.left(), "the fixture must scroll the draft");
                // Sweep the visible span, including the old internal stop.
                for step in 0..=16 {
                    let t = step as f32 / 16.0;
                    let x = origin.x + local_x(start) + (local_x(end) - local_x(start)) * t;
                    for y in [field.top() + 0.25, field.center().y, field.bottom() - 0.25] {
                        let at = egui::pos2(x, y);
                        assert!(field.contains(at));
                        assert!([start, end].contains(&launcher_caret_from_paint(&text, &galley, origin, at)));
                    }
                }
                // The terminal edge and the surrounding ordinary glyphs stay scalar-based.
                let after = egui::pos2(origin.x + local_x(terminal), field.center().y);
                assert_eq!(launcher_caret_from_paint(&text, &galley, origin, after), terminal);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn m44d_mixed_clusters_keep_reverse_selection_and_ime_at_painted_scroll_column() {
        use crate::bigpicture::osk::{
            library_launcher_caret_at, paint_single_line_selection, single_line_ime_cursor_rect,
        };
        let ctx = egui::Context::default();
        // Embedded project faces only: no host font discovery in this test.
        let mut fonts = egui::FontDefinitions::default();
        for (name, bytes) in [
            ("m44d-geist", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Geist-Bold.ttf")).as_slice()),
            ("m44d-inter", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf")).as_slice()),
        ] {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, name.into());
        }
        ctx.set_fonts(fonts);
        let theme = ui::Theme::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let prefix = "long synthetic editing draft ".repeat(12);
        let units = [
            "e\u{301}", "\u{1f1fa}\u{1f1f8}", "\u{1f1e8}\u{1f1f3}",
            "\u{2764}\u{fe0f}", "\u{1f469}\u{200d}\u{1f680}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
        ];
        let text = format!("{prefix}{}Z", units.concat());
        let mut start = prefix.chars().count();
        let mut spans = Vec::new();
        for unit in units {
            let end = start + unit.chars().count();
            spans.push((start, end));
            start = end;
        }
        for &(start, end) in &spans {
            assert_eq!(osk_cluster(&text, start, false), Some((start, end)));
            assert_eq!(osk_cluster(&text, end, true), Some((start, end)));
            for inside in start + 1..end {
                assert_eq!(osk_snap_caret(&text, inside), end);
                assert_eq!(launcher_selection_bounds(&text, inside..start), Some(start..end));
            }
        }
        for (scale, dpr) in [(1.0_f32, 1.0), (1.5, 1.5)] {
            ctx.set_pixels_per_point(dpr);
            let inner = egui::Rect::from_min_size(
                egui::pos2(36.0, 44.0), egui::vec2(210.0, 40.0) * scale);
            let narrow = egui::Rect::from_min_max(
                egui::pos2(inner.left() + 185.0 * scale, inner.top() + 2.0), inner.max);
            let font = egui::FontId::proportional(18.0 * scale);
            for &(start, end) in &spans {
                for (anchor, caret) in [(start, end), (end, start)] {
                    for visible in [inner, narrow, inner] {
                        let mut measured = None;
                        let mut output = ctx.run_ui(egui::RawInput::default(), |panel| {
                            let p = panel.painter().with_clip_rect(visible);
                            let ime = single_line_ime_cursor_rect(
                                &p, inner, &text, font.clone(), theme.text, caret);
                            let picked = library_launcher_caret_at(
                                &p, inner, &text, font.clone(), theme.text, caret, ime.center());
                            paint_single_line_selection(&p, inner, &text, "", font.clone(),
                                &theme, 0.0, true, caret, Some(anchor..caret));
                            measured = Some((ime, picked));
                        });
                        textures.finish(&mut output);
                        let (ime, picked) = measured.expect("real OSK frame");
                        let drawn = output.shapes.iter().find_map(|clipped| {
                            if clipped.clip_rect == visible {
                                if let egui::Shape::Text(shape) = &clipped.shape {
                                    if shape.galley.job.text == text { return Some(shape); }
                                }
                            }
                            None
                        }).expect("actual clipped draft TextShape");
                        assert!(drawn.pos.x < inner.left(), "fixture must horizontally scroll");
                        let x = |i| drawn.pos.x + drawn.galley.pos_from_cursor(
                            egui::text::CCursor::new(i)).min.x;
                        assert!(visible.contains_rect(ime));
                        assert!((ime.center().x - x(caret)).abs() < 0.01);
                        assert_eq!(picked, caret, "IME column must invert to the same painted cluster stop");
                        assert!(output.shapes.iter().any(|clipped| clipped.clip_rect == visible &&
                            matches!(&clipped.shape, egui::Shape::LineSegment { points, stroke }
                                if stroke.width == 2.5 && points.iter().all(|point| (point.x - x(caret)).abs() < 0.01))));
                        assert!(output.shapes.iter().any(|clipped| clipped.clip_rect == visible &&
                            matches!(&clipped.shape, egui::Shape::Rect(rect)
                                if rect.fill == theme.accent.gamma_multiply(0.35)
                                && (rect.rect.left() - x(start)).abs() < 0.01
                                && (rect.rect.right() - x(end)).abs() < 0.01)));
                        let cursor = ActivityCursor::capture(&text, picked, Some(anchor), false);
                        assert!(cursor.current(&text));
                        assert_eq!((cursor.caret, cursor.anchor), (caret, Some(anchor)));
                        assert!(!cursor.current(&format!("{text}!")));
                        for step in 0..=16 {
                            let at = egui::pos2(x(start) + (x(end) - x(start)) * step as f32 / 16.0,
                                visible.center().y);
                            if visible.contains(at) {
                                let stop = launcher_caret_from_paint(
                                    &text, &drawn.galley, drawn.pos, at);
                                assert!([start, end].contains(&stop), "visible pointer split cluster");
                            }
                        }
                    }
                }
            }
        }
    }

}
