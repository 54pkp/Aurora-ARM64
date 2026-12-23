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
    HomeRecentsCjk,
    HomeRecentsTextured,
    LibraryChrome,
    DetailChrome,
    SettingsChrome,
}

impl Scene {
    pub const ALL: [Self; 14] = [
        Self::HomeChrome,
        Self::HomeHeader,
        Self::HomeFooter,
        Self::HomeFooterWash,
        Self::HomeSearch,
        Self::HomeStatus,
        Self::HomeLowerTabs,
        Self::HomeRecents,
        Self::HomeRecentsTail,
        Self::HomeRecentsCjk,
        Self::HomeRecentsTextured,
        Self::LibraryChrome,
        Self::DetailChrome,
        Self::SettingsChrome,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scene| scene.name() == name)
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
            Self::HomeRecentsCjk => "home-recents-cjk",
            Self::HomeRecentsTextured => "home-recents-textured",
            Self::LibraryChrome => "library-chrome",
            Self::DetailChrome => "detail-chrome",
            Self::SettingsChrome => "settings-chrome",
        }
    }

    pub(crate) fn paint(self, p: &Painter, screen: Rect, textures: &[crate::FixtureTexture]) {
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

        if matches!(
            self,
            Self::HomeRecents
                | Self::HomeRecentsTail
                | Self::HomeRecentsCjk
                | Self::HomeRecentsTextured
        ) {
            let body = Rect::from_min_max(
                pos2(screen.left(), screen.top() + header_height(screen, scale)),
                pos2(
                    screen.right(),
                    screen.bottom() - footer_height(screen, scale),
                ),
            );
            paint_recents_fixture(p, body, scale, self, textures);
        }

        if textures.len() > crate::fixture::LOGO_INDEX {
            // Smoke-only body geometries: actual artwork, not a Library/Detail parity claim.
            match self {
                Self::LibraryChrome => {
                    let cell = 256.0;
                    let gap = 22.0;
                    let left = (screen.width() - (cell * 6.0 + gap * 5.0)) * 0.5;
                    for (i, texture) in textures
                        .iter()
                        .take(crate::fixture::COVER_COUNT)
                        .enumerate()
                    {
                        let rect = Rect::from_min_size(
                            pos2(left + (cell + gap) * i as f32, 185.0),
                            vec2(cell, 384.0),
                        );
                        image_cover(p, rect, i, texture.size());
                    }
                }
                Self::DetailChrome => {
                    let hero = crate::fixture::HERO_INDEX;
                    let logo = crate::fixture::LOGO_INDEX;
                    let rect = Rect::from_min_max(pos2(0.0, 60.0), pos2(screen.right(), 640.0));
                    image_cover(p, rect, hero, textures[hero].size());
                    let [w, h] = textures[logo].size();
                    let factor = (420.0 / w as f32).min(144.0 / h as f32);
                    let rect =
                        Rect::from_min_size(pos2(72.0, 472.0), vec2(w as f32, h as f32) * factor);
                    p.image(
                        crate::fixture::id(logo),
                        rect,
                        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                _ => {}
            }
        }

        if self != Self::HomeFooter {
            let avatar = textures.get(crate::fixture::AVATAR_INDEX);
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
                skip_avatar_fill: avatar.is_some(),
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
            if let Some(avatar) = avatar.filter(|_| layout.avatar_rect.is_positive()) {
                let p = p.with_clip_rect(layout.bar_rect);
                image_cover(
                    &p,
                    layout.avatar_rect,
                    crate::fixture::AVATAR_INDEX,
                    avatar.size(),
                );
                paint_avatar_presence_border(&p, layout.avatar_rect, state.presence, scale, true);
            }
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

pub(crate) fn fixture_fonts(cjk: bool, external: Option<&FontData>) -> FontDefinitions {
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
    if cjk || external.is_some() {
        const CJK: &[u8] = include_bytes!(
            "../../../apps/desktop/src/bigpicture/steam_ui/sort_font_w52/DroidSansFallback-W52.ttf"
        );
        let data = external
            .cloned()
            .unwrap_or_else(|| FontData::from_static(CJK));
        fonts.font_data.insert("fixture-cjk".into(), data.into());
        fonts.families.insert(
            FontFamily::Name("fixture-cjk".into()),
            vec!["fixture-cjk".into()],
        );
    }
    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "fixture-regular".into());
    proportional.push("fixture-icons".into());
    if cjk || external.is_some() {
        proportional.push("fixture-cjk".into());
    }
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

pub(crate) const CJK_TITLES: [&str; 6] = [
    "\u{597d}\u{53cb}",
    "\u{6b63}\u{5728}\u{73a9}",
    "\u{4f60}\u{4eec}\u{597d}",
    "\u{6211}\u{5728}\u{73a9}",
    "\u{540c}\u{597d}",
    "\u{597d}\u{65f6}",
];

fn paint_recents_fixture(
    p: &Painter,
    body: Rect,
    s: f32,
    scene: Scene,
    textures: &[crate::FixtureTexture],
) {
    const TITLES: [&str; 6] = [
        "Fixture One",
        "Fixture Two",
        "Fixture Three",
        "Fixture Four",
        "Fixture Five",
        "Fixture Six",
    ];
    let localized = scene == Scene::HomeRecentsCjk
        || (scene == Scene::HomeRecentsTextured && textures.len() > 1);
    let titles = if localized { CJK_TITLES } else { TITLES };
    let initial = compute_home_carousel_layout(body, body.top(), titles.len(), 0.0, s);
    let scroll = if scene == Scene::HomeRecentsTail {
        (initial.content_width - initial.strip_rect.width()).max(0.0)
    } else {
        0.0
    };
    let layout = compute_home_carousel_layout(body, body.top(), titles.len(), scroll, s);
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
            // Fixture paths drive User texture IDs, never the desktop's live URL loader.
            if scene == Scene::HomeRecentsTextured && !textures.is_empty() {
                let index = if textures.len() == 1 { 0 } else { card.index };
                image_cover(&p, shown, index, textures[index].size());
                if localized {
                    let caption = Rect::from_min_max(
                        pos2(shown.left(), shown.bottom() - 26.0 * s),
                        shown.right_bottom(),
                    );
                    p.rect_filled(caption, 0, Color32::from_black_alpha(210));
                    paint::line(
                        &p.with_clip_rect(caption),
                        caption.center(),
                        Align2::CENTER_CENTER,
                        titles[card.index],
                        w::font_bold(14.0 * s),
                        Color32::WHITE,
                        caption.width(),
                    );
                }
            } else {
                paint_home_capsule_placeholder(&p, shown, titles[card.index], s);
            }
            p.rect_stroke(
                shown,
                cr,
                capsule_default_keyline((1.0 * s).max(1.0)),
                StrokeKind::Inside,
            );
        }
    }
}

fn image_cover(p: &Painter, shown: Rect, index: usize, [w, h]: [usize; 2]) {
    let source = w as f32 / h as f32;
    let dest = shown.width() / shown.height();
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    let uv = Rect::from_center_size(pos2(0.5, 0.5), extent);
    p.image(crate::fixture::id(index), shown, uv, Color32::WHITE);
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
