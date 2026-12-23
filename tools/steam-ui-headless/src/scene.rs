//! Fixed, non-interactive state for the real Steam shell chrome painters.

use crate::steam_skin::{SpMetrics, SpPalette, SpTypography};
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Painter, Rect,
    Stroke, StrokeKind, pos2, vec2,
};
use glyphs::{GlyphStyle, SteamGlyph};
use paint::GlyphFamily;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scene {
    HomeChrome,
    HomeHeader,
    HomeFooter,
    HomeFooterWash,
}

impl Scene {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "home-chrome" => Some(Self::HomeChrome),
            "home-header" => Some(Self::HomeHeader),
            "home-footer" => Some(Self::HomeFooter),
            "home-footer-wash" => Some(Self::HomeFooterWash),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::HomeChrome => "home-chrome",
            Self::HomeHeader => "home-header",
            Self::HomeFooter => "home-footer",
            Self::HomeFooterWash => "home-footer-wash",
        }
    }

    pub(crate) fn paint(self, p: &Painter, screen: Rect) {
        let scale = 1.5;
        if self == Self::HomeFooterWash {
            // Preserve the original non-Odin smoke test and the one-argument CLI.
            let footer = Rect::from_min_max(pos2(0.0, screen.bottom() - 40.0), screen.max);
            paint_home_footer_wash(&p.with_clip_rect(footer), footer);
            return;
        }
        let chrome = Some(PageChrome::Home);
        if matches!(self, Self::HomeChrome | Self::HomeHeader) {
            let state = TopBarState {
                bg_opacity: 0.4,
                opaque: false,
                page_title: None,
                search_focused: false,
                home_edge_search: true,
                search_placeholder: "Search",
                download_summary: None,
                download_focused: false,
                unread_notifications: 1,
                bell_focused: false,
                is_recording: false,
                bluetooth_active: true,
                wifi_strength: Some(3),
                battery_percent: Some(82),
                battery_charging: false,
                clock_text: "10:09",
                avatar_initials: "AU",
                presence: UserPresence::Online,
                avatar_focused: false,
                skip_avatar_fill: false,
            };
            let layout = compute_top_bar_layout(
                screen,
                scale,
                state.download_summary.is_some(),
                state.is_recording,
                state.bluetooth_active,
                state.battery_percent.is_some(),
                chrome,
            );
            paint_top_bar_chrome(
                &p.with_clip_rect(layout.bar_rect),
                &layout,
                &state,
                scale,
                chrome,
            );
        }
        if matches!(self, Self::HomeChrome | Self::HomeFooter) {
            let bar = Rect::from_min_max(
                pos2(
                    screen.left(),
                    screen.bottom() - footer_height(screen, scale),
                ),
                screen.max,
            );
            let prompts = [
                (SteamGlyph::Steam, "Menu", true),
                (SteamGlyph::Menu, "Options", false),
                (SteamGlyph::FaceConfirm, "Select", false),
                (SteamGlyph::FaceBack, "Back", false),
            ]
            .into_iter()
            .enumerate()
            .map(|(hint_index, (glyph, label, align_left))| FooterPrompt {
                glyph,
                label,
                align_left,
                flashed: false,
                hint_index,
            })
            .collect::<Vec<_>>();
            // Return values are hit geometries only. Never register input or invoke an action.
            paint_footer_chrome_for_home(
                &p.with_clip_rect(bar),
                bar,
                &prompts,
                GlyphFamily::Xbox,
                scale,
                false,
                true,
                chrome,
            );
        }
    }
}

use crate::footer_wash::paint_home_footer_wash;

pub(crate) fn fixture_fonts() -> FontDefinitions {
    const REGULAR: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Regular.ttf");
    const MEDIUM: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Medium.ttf");
    const SEMIBOLD: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-SemiBold.ttf");
    const BOLD: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Bold.ttf");
    const ICONS: &[u8] = include_bytes!("../../../crates/ui/assets/Phosphor.ttf");
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        ("fixture-regular", REGULAR),
        ("medium", MEDIUM),
        ("semibold", SEMIBOLD),
        ("bold", BOLD),
        ("fixture-icons", ICONS),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(bytes).into());
    }
    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "fixture-regular".into());
    proportional.push("fixture-icons".into());
    let fallback = proportional.clone();
    for name in ["medium", "semibold", "bold"] {
        let mut family = vec![name.to_owned()];
        family.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    fonts
}

include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_paint.rs");

mod primitives {
    use egui::{Color32, CornerRadius, Painter, Rect, pos2};
    include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_geometry.rs");
}

mod glyphs {
    use super::{
        paint::GlyphFamily,
        primitives::{corner_radius, rect_is_finite, sanitize_scale},
        w,
    };
    use crate::steam_skin::{SpMetrics, SpPalette, SpTypography};
    use egui::text::{LayoutJob, TextFormat};
    use egui::{
        Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke,
        StrokeKind, pos2, vec2,
    };
    use std::sync::Arc;
    include!("../../../apps/desktop/src/bigpicture/steam_ui/glyph_paint.rs");
}

// Render-only counterparts of the small desktop painter facade. Font IDs refer
// only to fixture_fonts; the bounded line layout has no desktop QA recorder.
mod paint {
    use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, text::LayoutJob};

    pub const MIN_HIT_TARGET_PX: f32 = 44.0;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum GlyphFamily {
        Xbox,
        Nintendo,
        PlayStation,
        SteamDeck,
        Keyboard,
    }

    pub fn line(
        p: &Painter,
        pos: Pos2,
        align: Align2,
        text: &str,
        font: FontId,
        color: Color32,
        max_width: f32,
    ) -> Rect {
        let mut job = LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('\u{2026}');
        let galley = p.layout_job(job);
        let rect = align.anchor_size(pos, galley.size());
        p.galley(rect.min, galley, color);
        rect
    }
}

mod w {
    use egui::{Color32, FontFamily, FontId, Mesh, Painter, Rect};

    pub fn font(size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn font_medium(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("medium".into()))
    }
    pub fn font_semibold(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("semibold".into()))
    }
    pub fn font_bold(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("bold".into()))
    }

    pub fn gradient(p: &Painter, rect: Rect, a: Color32, b: Color32, horizontal: bool) {
        let mut mesh = Mesh::default();
        let (c0, c1, c2, c3) = if horizontal {
            (a, b, b, a)
        } else {
            (a, a, b, b)
        };
        mesh.colored_vertex(rect.left_top(), c0);
        mesh.colored_vertex(rect.right_top(), c1);
        mesh.colored_vertex(rect.right_bottom(), c2);
        mesh.colored_vertex(rect.left_bottom(), c3);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(mesh);
    }
}

mod icons {
    // Same Phosphor codepoints as crates/ui/src/icons.rs.
    pub const SEARCH: &str = "\u{E30C}";
    pub const DOWNLOAD: &str = "\u{E20C}";
    pub const BELL: &str = "\u{E0CE}";
    pub const USER: &str = "\u{E4C2}";
}
