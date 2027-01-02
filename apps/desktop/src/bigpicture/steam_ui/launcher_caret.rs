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
            // Supplementary-plane ideographic alternate reading marks (Nôm).
            0x16ff0..=0x16ff1 |
            0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0x1f3fb..=0x1f3ff |
            0xe0020..=0xe007f | 0xe0100..=0xe01ef)
    }

    // GB6-8: decomposed Korean syllables and precomposed LV/LVT followed
    // by a combining jamo must be one editing stop. This covers a common
    // CJK composition without merging independent neighbouring syllables.
    #[derive(Clone, Copy)]
    enum Hangul { L, V, T, Lv, Lvt, Other }
    fn hangul(c: char) -> Hangul {
        match c as u32 {
            0x1100..=0x115f | 0xa960..=0xa97c => Hangul::L,
            0x1160..=0x11a7 | 0xd7b0..=0xd7c6 => Hangul::V,
            0x11a8..=0x11ff | 0xd7cb..=0xd7fb => Hangul::T,
            n @ 0xac00..=0xd7a3 if (n - 0xac00) % 28 == 0 => Hangul::Lv,
            0xac00..=0xd7a3 => Hangul::Lvt,
            _ => Hangul::Other,
        }
    }
    fn joins_hangul(p: char, c: char) -> bool {
        use Hangul::*;
        matches!((hangul(p), hangul(c)),
            (L, L | V | Lv | Lvt) | (Lv | V, V | T) | (Lvt | T, T))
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
                    && (joins_hangul(p, c) || extend(c) || c == '\u{200d}' || (p == '\u{200d}' && pictograph_zwj && pictographic(c))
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
    fn m48s_scrolled_han_reading_mark_is_atomic_next_to_emoji() {
        let prefix = "Long search draft, ".repeat(12);
        let start = prefix.chars().count();
        let end = start + 2;
        let suffix = "\u{1f469}\u{200d}\u{1f4bb}\u{6587}Z";
        for mark in ['\u{16ff0}', '\u{16ff1}'] {
            let query = format!("{prefix}\u{5c71}{mark}{suffix}");
            assert_eq!(osk_cluster(&query, start, false), Some((start, end)));
            assert_eq!(osk_cluster(&query, end, true), Some((start, end)));
            assert_eq!(osk_snap_caret(&query, start + 1), end);
            assert_eq!(launcher_selection_bounds(&query, end..start + 1), Some(start..end));
            assert_eq!(osk_cluster(&query, end + 1, false), Some((end, end + 3)));
            // These are the exact ranges the real host deletion routines use.
            // The live OskState mutation is tested separately in steam_ui::mod.
            for (caret, backwards) in [(end, true), (start, false)] {
                let (a, b) = osk_cluster(&query, caret, backwards).unwrap();
                let remaining: String = query.chars().enumerate()
                    .filter_map(|(i, ch)| (!(a..b).contains(&i)).then_some(ch))
                    .collect();
                assert_eq!((a, b), (start, end));
                assert_eq!(remaining, format!("{prefix}{suffix}"));
            }
            for (scale, dpr) in [(1.0, 1.0), (1.25, 1.25), (1.42, 1.42), (1.5, 1.5)] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(dpr);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut observation = None;
                let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let galley = ui.painter().layout_no_wrap(
                        query.clone(), egui::FontId::proportional(18.0 * scale),
                        egui::Color32::WHITE,
                    );
                    let x = |i| galley.pos_from_cursor(egui::text::CCursor::new(i)).min.x;
                    let clip = egui::Rect::from_min_size(
                        egui::pos2(80.0, 36.0), egui::vec2(180.0, 40.0) * scale,
                    );
                    let stroke = (2.0_f32 * scale).clamp(1.0, 3.0);
                    let origin = egui::pos2(
                        visible_single_line_origin(clip.left(), x(query.chars().count()),
                            clip, stroke, 6.0 * scale),
                        clip.center().y - galley.size().y * 0.5,
                    );
                    let mut samples = Vec::new();
                    for pair in [(start, end), (end, end + 3)] {
                        for step in 1..16 {
                            let sample = x(pair.0) + (x(pair.1) - x(pair.0)) * step as f32 / 16.0;
                            let at = egui::pos2(origin.x + sample, clip.center().y);
                            let picked = launcher_caret_from_paint(&query, &galley, origin, at);
                            samples.push((clip.contains(at), [pair.0, pair.1].contains(&picked)));
                        }
                    }
                    observation = Some((origin.x < clip.left(), samples));
                });
                textures.finish(&mut frame);
                let (scrolled, samples) = observation.expect("real paint frame");
                assert!(scrolled);
                assert_eq!(samples.len(), 30);
                for (inside, atomic) in samples {
                    assert!(inside);
                    assert!(atomic);
                }
            }
        }
        // The mark does not bridge a control or join an adjacent independent emoji.
        assert_eq!(osk_cluster_spans("\r\u{16ff0}\u{1f642}"), [(0, 1), (1, 2), (2, 3)]);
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
    fn m46n_search_current_clipped_galley_keeps_fullwidth_and_emoji_boundaries() {
        use super::super::{
            expanded_search_editor_caret_with_text, expanded_search_editor_clip, home_css_unit,
            install_chrome_footer_test_fonts, search_label_unit, search_query_ink,
        };
        use egui::{Rect, pos2, vec2};

        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let prefix = "long search draft ".repeat(12);
        let start = prefix.chars().count() + 3;
        let end = start + 3;
        // Fullwidth punctuation before/after a keycap, then a distinct ZWJ sequence.
        let query = format!("{prefix}\u{4f60}\u{597d}\u{ff0c}1\u{fe0f}\u{20e3}\u{3002}\u{1f642}\u{200d}\u{2194}\u{fe0f}X");
        let draft_caret = query.chars().count();
        assert_eq!(osk_cluster(&query, start, false), Some((start, end)));
        assert_eq!(launcher_selection_bounds(&query, end - 1..start), Some(start..end));
        let saved = ActivityCursor::capture(&query, end - 1, Some(start), false);
        assert!(saved.current(&query));
        assert!(!saved.current(&query.replace('\u{3002}', "\u{ff01}")));

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 350.0));
        let field = Rect::from_min_size(pos2(48.0, 45.0), vec2(255.0, 44.0));
        let loose = Rect::from_min_max(pos2(83.0, 46.0), pos2(292.0, 87.0));
        let forced = Rect::from_min_max(pos2(136.0, 50.0), pos2(268.0, 82.0));
        let mut covered = [false; 2];
        for (dpr, text, limit) in [
            (1.0, 1.0, loose),
            (1.42, 1.42, forced),
            (1.5, 1.5, forced),
            (1.0, 1.0, loose),
        ] {
            ctx.set_pixels_per_point(dpr);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let p = ui.painter().with_clip_rect(limit);
                    let layout_scale = 1.0;
                    let fitted = search_label_unit(field, layout_scale, text);
                    let band = expanded_search_editor_clip(&p, field, layout_scale);
                    let text_x = field.left() + 40.0 * home_css_unit(layout_scale);
                    let (galley, origin, caret_px) =
                        search_query_ink(&p, field, text_x, layout_scale, fitted, &query, draft_caret);
                    assert_eq!(galley.rows.len(), 1);
                    assert!(origin.x < band.left(), "fixture must scroll the actual shaped line");
                    let pick = |at| {
                        expanded_search_editor_caret_with_text(
                            &p, field, layout_scale, text, &query, draft_caret, at,
                        )
                    };
                    let at = |i| pos2(origin.x + galley.pos_from_cursor(
                        egui::text::CCursor::new(i)).min.x, band.center().y);
                    let caret = pos2(origin.x + caret_px, band.center().y);
                    assert!(band.contains(caret));
                    assert_eq!(pick(caret), draft_caret);
                    for i in [start - 1, start, end, end + 1, draft_caret] {
                        if band.contains(at(i)) {
                            assert_eq!(pick(at(i)), i, "visible punctuation/cluster stop shifted");
                        }
                    }
                    for i in start + 1..end {
                        if band.contains(at(i)) {
                            let picked = pick(at(i));
                            assert!([start, end].contains(&picked));
                            covered[usize::from(limit == forced)] = true;
                        }
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(covered, [true, true], "exercise internal keycap hits before and during clipping");
    }

    #[test]
    fn m45d_mixed_reverse_cursor_rejects_equal_length_replacement_and_collapsed_anchors() {
        // Adjacent flag pairs must stay separate; the following ZWJ emoji is one stop.
        let text = "e\u{301}\u{1f1fa}\u{1f1f8}\u{1f1e8}\u{1f1f3}\u{1f469}\u{200d}\u{1f680}Z";
        let cursor = ActivityCursor::capture(text, 3, Some(7), false);
        assert_eq!((cursor.caret, cursor.anchor), (4, Some(9)));
        assert_eq!(launcher_selection_bounds(text, cursor.anchor.unwrap()..cursor.caret), Some(4..9));
        assert!(cursor.current(text));
        assert!(!cursor.current(&text.replace('Z', "!"))); // Same scalar count, different revision.

        let collapsed = ActivityCursor::capture(text, 7, Some(8), false);
        assert_eq!((collapsed.caret, collapsed.anchor), (9, None));
        assert_eq!(launcher_selection_bounds(text, 9..9), None);
    }

    #[test]
    fn m54y_mixed_cjk_composed_stops_include_decomposed_hangul() {
        let parts = [
            "e\u{301}", "\u{5c71}\u{302b}", "\u{1100}\u{1161}\u{11a8}",
            "\u{ac00}\u{11a8}", "\u{ac01}\u{11a8}",
            "\u{1f1e8}\u{1f1f3}", "\u{1f1fa}\u{1f1f8}",
            "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}", "1\u{fe0f}\u{20e3}",
            "\u{fb01}", "f", "i", "Z",
        ];
        // Use separators for Hangul clusters that are deliberately distinct.
        let text = parts.join("|");
        let mut expected = Vec::new();
        let mut at = 0;
        for (i, part) in parts.iter().enumerate() {
            let end = at + part.chars().count();
            expected.push((at, end));
            if i + 1 < parts.len() { expected.push((end, end + 1)); }
            at = end + 1;
        }
        assert_eq!(osk_cluster_spans(&text), expected);
        for &(start, end) in &expected {
            assert_eq!(osk_cluster(&text, start, false), Some((start, end)));
            assert_eq!(osk_cluster(&text, end, true), Some((start, end)));
            for i in start + 1..end {
                assert_eq!(osk_snap_caret(&text, i), end);
                assert_eq!(launcher_selection_bounds(&text, i..start), Some(start..end));
            }
        }
        // Adjacent syllables, explicit Hangul control boundary and compatibility
        // jamo are not indiscriminately welded together.
        assert_eq!(osk_cluster_spans("\u{1100}\u{1161}\u{11a8}\u{1102}\u{1161}"), [(0, 3), (3, 5)]);
        assert_eq!(osk_cluster_spans("\u{1100}\r\u{1161}"), [(0, 1), (1, 2), (2, 3)]);
        assert_eq!(osk_cluster_spans("\u{3131}\u{314f}"), [(0, 1), (1, 2)]);
        assert_eq!(osk_cluster_spans("\u{a960}\u{d7b0}\u{d7cb}"), [(0, 3)]);
    }

    #[test]
    fn m54y_mixed_direction_and_touch_reuse_real_scrolled_galley_stops() {
        // Mix every cluster in one text; each individual touch is projected
        // from the same shaped galley that owns the controller caret location.
        let tail = ["e\u{301}", "\u{5c71}\u{302b}", "\u{1100}\u{1161}\u{11a8}",
            "\u{1f1e8}\u{1f1f3}", "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}",
            "\u{fb01}", "Z"];
        let prefix = "long launcher draft ".repeat(12);
        let text = format!("{prefix}{}", tail.concat());
        let mut spans = Vec::new();
        let mut at = prefix.chars().count();
        for part in tail {
            let end = at + part.chars().count();
            spans.push((at, end));
            at = end;
        }
        for (scale, dpr) in [(1.0, 1.0), (1.25, 1.25), (1.42, 1.42), (1.5, 1.5)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(dpr);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut samples = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let galley = ui.painter().layout_no_wrap(text.clone(),
                    egui::FontId::proportional(18.0 * scale), egui::Color32::WHITE);
                let local_x = |i| galley.pos_from_cursor(egui::text::CCursor::new(i)).min.x;
                let field = egui::Rect::from_min_size(egui::pos2(90.0, 55.0),
                    egui::vec2(280.0, 40.0) * scale);
                for &(start, end) in &spans {
                    // Right-hand controller movement, then choose a touch
                    // between boundaries. Repaint at the returned exact stop.
                    let right = osk_cluster(&text, start, false).unwrap().1;
                    let origin = egui::pos2(
                        visible_single_line_origin(field.left() - local_x(start), local_x(right),
                            field, 2.0 * scale, 4.0 * scale),
                        field.center().y - galley.size().y * 0.5,
                    );
                    for n in 1..8 {
                        let col = local_x(start) + (local_x(end) - local_x(start)) * n as f32 / 8.0;
                        for y in [field.top() + 0.25, field.center().y, field.bottom() - 0.25] {
                            let hit = egui::pos2(origin.x + col, y);
                            let picked = launcher_caret_from_paint(&text, &galley, origin, hit);
                            let cursor = ActivityCursor::capture(&text, picked, None, false);
                            let left = osk_cluster(&text, end, true).unwrap().0;
                            let painted = egui::Rect::from_min_size(
                                egui::pos2(origin.x + local_x(cursor.caret), origin.y),
                                egui::vec2(2.0 * scale, galley.size().y));
                            samples.push((start, end, right, left, picked, cursor.caret,
                                field.contains(hit), origin.x < field.left(), painted.min.x.is_finite(),
                                (painted.min.x - origin.x - local_x(picked)).abs()));
                        }
                    }
                }
            });
            textures.finish(&mut output);
            assert_eq!(samples.len(), spans.len() * 21);
            for (start, end, right, left, picked, saved, visible, scrolled, finite, delta) in samples {
                assert_eq!((right, left), (end, start), "controller movement split the glyph cluster");
                assert!([start, end].contains(&picked), "touch split the glyph cluster");
                assert_eq!(saved, picked);
                assert!(visible && scrolled && finite);
                assert!(delta < 0.01, "painted insertion rectangle shifted from selected galley stop");
            }
        }
    }

    #[test]
    fn m56w_pinyin_selection_replacement_and_clipped_touch_follow_current_clusters() {
        // Synthetic committed draft (not a command), and a distinct transient
        // pinyin spelling. The shared leaf owns scalar geometry only; actual
        // composition/commit ownership remains at the OSK caller.
        let prefix = "fixture ".repeat(24);
        let pinyin = "lu\u{0308}\u{030c}";
        let selected = "u\u{0308}\u{030c}\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}";
        let old = format!("{prefix}L{selected}Z");
        let a = prefix.chars().count() + 1;
        let b = a + selected.chars().count();
        let selected_range = launcher_selection_bounds(&old, b - 1..a + 1).unwrap();
        assert_eq!(selected_range, a..b);
        assert_eq!(launcher_selection_bounds(&old, a + 1..b - 1), Some(a..b));
        let cursor = ActivityCursor::capture(&old, a, Some(b), false);
        assert!(cursor.current(&old));
        assert_eq!((cursor.caret, cursor.anchor), (a, Some(b)));
        let commit = "\u{7eff}\u{302b}\u{1f468}\u{200d}\u{1f4bb}";
        let byte = |i| old.char_indices().nth(i).map_or(old.len(), |(n, _)| n);
        let mut current = old.clone();
        current.replace_range(byte(selected_range.start)..byte(selected_range.end), commit);
        let end = a + commit.chars().count();
        assert_eq!(current, format!("{prefix}L{commit}Z"));
        assert!(!cursor.current(&current), "a prior selection cannot be reapplied");
        assert_eq!(osk_cluster(&current, a + 1, false), Some((a, a + 2)));
        assert_eq!(osk_cluster(&current, end - 1, false), Some((a + 2, end)));
        assert_eq!(osk_cluster_spans(pinyin), [(0, 1), (1, 4)]);
        let mut observations = 0usize;
        for (scale, dpr) in [(1.0, 1.0), (1.42, 1.25), (1.5, 1.5)] {
            for width in [76.0, 260.0] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(dpr);
                let mut textures = crate::test_textures::FrameTextures::default();
                for (draft, starts) in [(&old, [a, a + 3, b]),
                    (&current, [a, a + 2, end])] {
                    for pair in starts.windows(2) {
                        let mut measurements = Vec::new();
                        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                            let galley = ui.painter().layout_no_wrap(draft.clone(),
                                egui::FontId::proportional(18.0 * scale), egui::Color32::WHITE);
                            let field = egui::Rect::from_min_size(egui::pos2(70.0, 40.0),
                                egui::vec2(width * scale, 43.0 * scale));
                            let clip = field.intersect(egui::Rect::from_min_max(
                                egui::pos2(field.left() + 11.0 * scale, field.top() + 2.0),
                                egui::pos2(field.right() - 5.0 * scale, field.bottom() - 2.0)));
                            let x = |i| galley.pos_from_cursor(egui::text::CCursor::new(i)).min.x;
                            let stroke = 2.5;
                            let origin = egui::pos2(visible_single_line_origin(
                                field.left(), x(pair[1]), clip, stroke, stroke * 0.5),
                                field.center().y - galley.size().y * 0.5);
                            assert!(origin.x < field.left());
                            for step in 0..=16 {
                                let column = origin.x + x(pair[0])
                                    + (x(pair[1]) - x(pair[0])) * step as f32 / 16.0;
                                if column < clip.left() || column > clip.right() { continue; }
                                for y in [clip.top() + 0.1, clip.center().y, clip.bottom() - 0.1] {
                                    let picked = launcher_caret_from_paint(draft, &galley, origin,
                                        egui::pos2(column, y));
                                    let saved = ActivityCursor::capture(draft, picked, None, false);
                                    measurements.push((picked, saved.caret, column, x(picked),
                                        x(pair[0]), x(pair[1]), origin.x));
                                }
                            }
                        });
                        textures.finish(&mut frame);
                        assert!(!measurements.is_empty(), "both widths must exercise actual visible hits");
                        for (picked, saved, column, local, left, right, origin) in measurements {
                            assert!(pair.contains(&picked), "hit split a committed cluster");
                            assert_eq!(picked, saved);
                            // On positive-width clusters, the nearest legal
                            // shaped endpoint is the insertion stop. Tolerance
                            // only covers floating-point ties, not text offset.
                            let nearest = (column - origin - left).abs().min((column - origin - right).abs());
                            assert!((column - origin - local).abs() <= nearest + 0.02);
                            observations += 1;
                        }
                    }
                }
            }
        }
        assert!(observations >= 300);
    }

}
