//! Fixed, non-interactive state for the real Steam shell chrome painters.

use crate::steam_skin::{SpMetrics, SpPalette, SpTypography};
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Mesh, Painter,
    Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
use glyphs::{GlyphStyle, SteamGlyph};
use paint::GlyphFamily;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scene {
    HomeChrome,
    HomeHeader,
    HomeFooter,
    HomeFooterWash,
    HomeSearch,
    HomeStatus,
    HomeLowerTabs,
    HomeRecents,
    HomeRecentsTail,
    LibraryChrome,
    DetailChrome,
    SettingsChrome,
}

impl Scene {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "home-chrome" => Some(Self::HomeChrome),
            "home-header" => Some(Self::HomeHeader),
            "home-footer" => Some(Self::HomeFooter),
            "home-footer-wash" => Some(Self::HomeFooterWash),
            "home-search" => Some(Self::HomeSearch),
            "home-status" => Some(Self::HomeStatus),
            "home-lower-tabs" => Some(Self::HomeLowerTabs),
            "home-recents" => Some(Self::HomeRecents),
            "home-recents-tail" => Some(Self::HomeRecentsTail),
            "library-chrome" => Some(Self::LibraryChrome),
            "detail-chrome" => Some(Self::DetailChrome),
            "settings-chrome" => Some(Self::SettingsChrome),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::HomeChrome => "home-chrome",
            Self::HomeHeader => "home-header",
            Self::HomeFooter => "home-footer",
            Self::HomeFooterWash => "home-footer-wash",
            Self::HomeSearch => "home-search",
            Self::HomeStatus => "home-status",
            Self::HomeLowerTabs => "home-lower-tabs",
            Self::HomeRecents => "home-recents",
            Self::HomeRecentsTail => "home-recents-tail",
            Self::LibraryChrome => "library-chrome",
            Self::DetailChrome => "detail-chrome",
            Self::SettingsChrome => "settings-chrome",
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
        let page = match self {
            Self::LibraryChrome => PageChrome::Library,
            Self::DetailChrome => PageChrome::Detail,
            Self::SettingsChrome => PageChrome::Settings,
            _ => PageChrome::Home,
        };
        let home = page == PageChrome::Home;
        let opaque = page == PageChrome::Settings;
        let chrome = Some(page);

        if matches!(self, Self::HomeRecents | Self::HomeRecentsTail) {
            let body = Rect::from_min_max(
                pos2(screen.left(), screen.top() + header_height(screen, scale)),
                pos2(
                    screen.right(),
                    screen.bottom() - footer_height(screen, scale),
                ),
            );
            paint_recents_fixture(p, body, scale, self == Self::HomeRecentsTail);
        }

        if self != Self::HomeFooter {
            let rich_status = self == Self::HomeStatus;
            let search_focused = self == Self::HomeSearch;
            let state = TopBarState {
                bg_opacity: if rich_status || search_focused || self == Self::HomeLowerTabs {
                    1.0
                } else {
                    0.4
                },
                opaque,
                page_title: opaque.then_some("Settings"),
                search_focused,
                home_edge_search: home,
                search_placeholder: "Search games",
                download_summary: rich_status.then_some((0.42, "42%")),
                download_focused: false,
                unread_notifications: if rich_status { 9 } else { 1 },
                bell_focused: rich_status,
                is_recording: rich_status,
                bluetooth_active: true,
                wifi_strength: Some(if rich_status { 0 } else { 3 }),
                battery_percent: Some(if rich_status { 23 } else { 82 }),
                battery_charging: rich_status,
                clock_text: "10:09",
                avatar_initials: "A",
                presence: if rich_status {
                    UserPresence::InGame
                } else {
                    UserPresence::Online
                },
                avatar_focused: false,
                skip_avatar_fill: false,
            };
            let mut layout = compute_top_bar_layout(
                screen,
                scale,
                state.download_summary.is_some(),
                state.is_recording,
                state.bluetooth_active,
                state.battery_percent.is_some(),
                chrome,
            );
            // The desktop adjusts the same pure search geometry before painting.
            layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, home);
            paint_top_bar_chrome(
                &p.with_clip_rect(layout.bar_rect),
                &layout,
                &state,
                scale,
                chrome,
            );
        }
        if self != Self::HomeHeader {
            let bar = Rect::from_min_max(
                pos2(
                    screen.left(),
                    screen.bottom() - footer_height(screen, scale),
                ),
                screen.max,
            );
            // Fixed English hints model the real per-page footer actions but never bind input.
            use SteamGlyph::*;
            let hints: &[(SteamGlyph, &str, bool)] = match (page, self) {
                (PageChrome::Home, Self::HomeLowerTabs) => &[
                    (Steam, "Menu", true),
                    (Lb, "", false),
                    (Rb, "Switch tabs", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back to top", false),
                ],
                (PageChrome::Home, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Options", false),
                    (FaceConfirm, "Select", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Library, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Sort", false),
                    (FaceX, "Filters", false),
                    (FaceY, "Search", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Detail, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Options", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Settings, _) => {
                    &[(FaceConfirm, "Select", false), (FaceBack, "Back", false)]
                }
            };
            let prompts = hints
                .iter()
                .enumerate()
                .map(|(hint_index, &(glyph, label, align_left))| FooterPrompt {
                    glyph,
                    label,
                    align_left,
                    flashed: false,
                    hint_index,
                })
                .collect::<Vec<_>>();
            // Return values describe hit geometry only; no input is registered.
            paint_footer_chrome_for_home(
                &p.with_clip_rect(bar),
                bar,
                &prompts,
                GlyphFamily::Xbox,
                scale,
                opaque,
                home,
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
    // The standalone egui build need not have its default mono font bundled.
    // Keep a checked-in numeric fallback for battery and status readouts.
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push("fixture-regular".into());
    for name in ["medium", "semibold", "bold"] {
        let mut family = vec![name.to_owned()];
        family.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    fonts
}

include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_paint.rs");
include!("../../../apps/desktop/src/bigpicture/steam_ui/home_recents_paint.rs");
include!("../../../apps/desktop/src/bigpicture/steam_ui/capsule_fallback_paint.rs");

fn paint_recents_fixture(p: &Painter, body: Rect, s: f32, tail: bool) {
    const TITLES: [&str; 6] = [
        "Fixture One",
        "Fixture Two",
        "Fixture Three",
        "Fixture Four",
        "Fixture Five",
        "Fixture Six",
    ];
    let initial = compute_home_carousel_layout(body, body.top(), TITLES.len(), 0.0, s);
    let scroll = if tail {
        (initial.content_width - initial.strip_rect.width()).max(0.0)
    } else {
        0.0
    };
    let layout = compute_home_carousel_layout(body, body.top(), TITLES.len(), scroll, s);
    let p = p.with_clip_rect(body);
    paint::line(
        &p,
        layout.header_rect.left_center(),
        Align2::LEFT_CENTER,
        "Recent Games",
        w::font_bold(20.0 * s),
        SpPalette::HIGH_EMPHASIS,
        layout.header_rect.width(),
    );
    if let Some(separator) = layout.featured_separator {
        paint_vertical_featured_separator(&p, separator);
    }
    for card in layout.cards {
        let shown = card.rect;
        if !shown.intersects(body) {
            continue;
        }
        if card.is_go_to_library {
            paint_home_library_tail(&p, shown, false, s, "View more in your Library");
        } else {
            let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
            paint_capsule_resting_shadow(&p, shown, cr, s);
            paint_unloaded_capsule_background(&p, shown, cr);
            paint_home_capsule_placeholder(&p, shown, TITLES[card.index], s);
            p.rect_stroke(
                shown,
                cr,
                capsule_default_keyline((1.0 * s).max(1.0)),
                StrokeKind::Inside,
            );
        }
    }
}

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

    // Same premultiplied channel interpolation as ui::widgets::mix.
    pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        Color32::from_rgba_premultiplied(
            l(a.r(), b.r()),
            l(a.g(), b.g()),
            l(a.b(), b.b()),
            l(a.a(), b.a()),
        )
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
    pub const CONTROLLER: &str = "\u{E26E}";
    pub const BOOKS: &str = "\u{E758}";
}
