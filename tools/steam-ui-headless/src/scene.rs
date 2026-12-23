//! Fixed, non-interactive state for the real Steam shell chrome painters.

use crate::{
    CaptureCanvas,
    fixture::FixtureFonts,
    steam_skin::{SpMetrics, SpPalette, SpTypography},
};
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Mesh, Painter,
    Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
use glyphs::{GlyphStyle, SteamGlyph};
use i18n::{Lang, tr_for_language};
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

    pub(crate) fn paint(
        self,
        p: &Painter,
        screen: Rect,
        canvas: CaptureCanvas,
        language: Lang,
        textures: &[crate::FixtureTexture],
        home_focus: Option<usize>,
    ) {
        let scale = canvas.chrome_scale;
        let bottom_height = canvas
            .footer_css
            .unwrap_or_else(|| footer_height(screen, scale));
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
                pos2(screen.right(), screen.bottom() - bottom_height),
            );
            if let (Self::HomeRecentsTextured, Some(focused)) = (self, home_focus) {
                paint_bound_home(p, screen, textures, focused);
            } else {
                paint_recents_fixture(p, body, scale, self, language, textures);
            }
        }

        if textures.len() > crate::fixture::LOGO_INDEX {
            // Smoke-only body geometries: actual artwork, not a Library/Detail parity claim.
            match self {
                Self::LibraryChrome if home_focus.is_some() => {
                    paint_bound_library(p, screen, textures);
                }
                Self::LibraryChrome => {
                    // These body stubs are still specified in physical pixels.
                    // Keep their baseline dimensions while calibrating chrome.
                    let cell = canvas.logical(256.0);
                    let gap = canvas.logical(22.0);
                    let left = (screen.width() - (cell * 6.0 + gap * 5.0)) * 0.5;
                    for (i, texture) in textures
                        .iter()
                        .take(crate::fixture::COVER_COUNT)
                        .enumerate()
                    {
                        let rect = Rect::from_min_size(
                            pos2(left + (cell + gap) * i as f32, canvas.logical(185.0)),
                            vec2(cell, canvas.logical(384.0)),
                        );
                        image_cover(p, rect, i, texture.size());
                    }
                }
                Self::DetailChrome if home_focus.is_some() => {
                    paint_bound_detail(p, screen, textures);
                }
                Self::DetailChrome => {
                    let hero = crate::fixture::HERO_INDEX;
                    let logo = crate::fixture::LOGO_INDEX;
                    let rect = Rect::from_min_max(
                        pos2(0.0, canvas.logical(60.0)),
                        pos2(screen.right(), canvas.logical(640.0)),
                    );
                    image_cover(p, rect, hero, textures[hero].size());
                    let [w, h] = textures[logo].size();
                    let factor =
                        (canvas.logical(420.0) / w as f32).min(canvas.logical(144.0) / h as f32);
                    let rect = Rect::from_min_size(
                        pos2(canvas.logical(72.0), canvas.logical(472.0)),
                        vec2(w as f32, h as f32) * factor,
                    );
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
                page_title: opaque.then_some(tr_for_language(language, "Settings")),
                search_focused,
                home_edge_search: home,
                search_placeholder: tr_for_language(language, "Search games"),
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
                pos2(screen.left(), screen.bottom() - bottom_height),
                screen.max,
            );
            // Production locale keys, painted without binding input.
            use SteamGlyph::*;
            let hints: &[(SteamGlyph, &str, bool)] = match (page, self) {
                (PageChrome::Home, Self::HomeLowerTabs) => &[
                    (Steam, "Menu", true),
                    (Lb, "", false),
                    (Rb, "Switch tabs|home", false),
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
                    label: tr_for_language(language, label),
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

pub(crate) fn fixture_fonts(cjk: bool, external: Option<&FixtureFonts>) -> FontDefinitions {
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
            .map(|fonts| fonts.regular.clone())
            .unwrap_or_else(|| FontData::from_static(CJK).into());
        fonts.font_data.insert("fixture-cjk".into(), data);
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
    let cjk_bold = external.and_then(|fonts| fonts.bold.clone());
    let has_cjk_bold = cjk_bold.is_some();
    if let Some(data) = cjk_bold {
        fonts.font_data.insert("fixture-cjk-bold".into(), data);
    }
    for name in ["medium", "semibold", "bold"] {
        let mut family = vec![name.to_owned()];
        if name == "bold" && has_cjk_bold {
            family.push("fixture-cjk-bold".into());
        }
        family.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    fonts
}

include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_paint.rs");
include!("../../../apps/desktop/src/bigpicture/steam_ui/home_recents_paint.rs");
include!("../../../apps/desktop/src/bigpicture/steam_ui/capsule_fallback_paint.rs");

// Validate the real localized labels as well as the synthetic Han smoke titles.
pub(crate) const LOCALIZED_KEYS: &[&str] = &[
    "Menu",
    "Options",
    "Select",
    "Quick Access",
    "Back",
    "Back to top",
    "Switch tabs|home",
    "Sort",
    "Filters",
    "Search",
    "Settings",
    "Search games",
    "Recent Games|home",
    "View more in your Library",
];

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
    language: Lang,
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
        tr_for_language(language, "Recent Games|home"),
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
            paint_home_library_tail(
                &p,
                shown,
                false,
                s,
                tr_for_language(language, "View more in your Library"),
            );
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

// Only the three documented snapshot bodies use these measured CSS
// rectangles. Keep the production chrome/painters independent of fixture IDs.
fn snapshot_rect(screen: Rect, [x, y, w, h]: [f32; 4]) -> Rect {
    let s = screen.width() / 1353.5;
    Rect::from_min_size(screen.min + vec2(x * s, y * s), vec2(w * s, h * s))
}

fn paint_bound_home(p: &Painter, screen: Rect, textures: &[crate::FixtureTexture], focused: usize) {
    use crate::fixture::{COVER_COUNT, HOME_FOCUS_HEADER_INDEX, HOME_HERO_INDEX};

    let hero = snapshot_rect(screen, [-32.0, -32.0, 1446.5, 760.0]);
    image_cover(p, hero, HOME_HERO_INDEX, textures[HOME_HERO_INDEX].size());
    let fade = snapshot_rect(screen, [0.0, 120.0, 1353.5, 610.0]);
    w::gradient(
        p,
        fade,
        Color32::TRANSPARENT,
        Color32::from_rgb(14, 20, 27),
        false,
    );

    // These are the six manifested positions of the first-focus snapshot.
    // Hushwood occupies the DOM column at 824.5 CSS px but is not present in
    // the sanitized fixture inventory or its binding. Keep the real gap so
    // the three verified covers after it remain at their own capture bounds.
    const FIRST_FOCUS_X: [f32; COVER_COUNT] = [26.5, 511.5, 668.0, 981.0, 1137.0, 1293.5];
    let mut packed_x = 26.5;
    for (index, texture) in textures.iter().take(COVER_COUNT).enumerate() {
        let x = if focused == 0 {
            FIRST_FOCUS_X[index]
        } else {
            packed_x
        };
        let selected = index == focused;
        let (rect, slot) = if selected {
            (
                snapshot_rect(screen, [x, 406.0, 480.5, 224.5]),
                HOME_FOCUS_HEADER_INDEX,
            )
        } else {
            (snapshot_rect(screen, [x, 408.5, 146.0, 219.5]), index)
        };
        paint_capsule_resting_shadow(p, rect, CornerRadius::ZERO, screen.width() / 1353.5);
        image_cover(
            p,
            rect,
            slot,
            if selected {
                textures[slot].size()
            } else {
                texture.size()
            },
        );
        if selected {
            p.rect_stroke(
                rect,
                0,
                Stroke::new(2.0, Color32::WHITE),
                StrokeKind::Outside,
            );
        }
        packed_x += if selected { 485.0 } else { 156.5 };
    }
}

fn paint_bound_library(p: &Painter, screen: Rect, textures: &[crate::FixtureTexture]) {
    use crate::fixture::{LIBRARY_COUNT, LIBRARY_FIRST_INDEX};
    const COLUMNS: [f32; 6] = [46.0, 264.0, 482.0, 699.5, 917.5, 1135.5];
    for index in 0..LIBRARY_COUNT {
        let slot = LIBRARY_FIRST_INDEX + index;
        let rect = if index == 0 {
            snapshot_rect(screen, [41.5, 141.5, 181.0, 271.5])
        } else {
            snapshot_rect(
                screen,
                [
                    COLUMNS[index % 6],
                    148.5 + 300.0 * (index / 6) as f32,
                    172.0,
                    258.0,
                ],
            )
        };
        image_cover(p, rect, slot, textures[slot].size());
        if index == 0 {
            p.rect_stroke(
                rect,
                0,
                Stroke::new(2.0, Color32::WHITE),
                StrokeKind::Outside,
            );
        }
    }
}

fn paint_bound_detail(p: &Painter, screen: Rect, textures: &[crate::FixtureTexture]) {
    use crate::fixture::{HERO_INDEX, LOGO_INDEX};
    let hero = snapshot_rect(screen, [0.0, 0.0, 1353.5, 350.5]);
    image_cover(p, hero, HERO_INDEX, textures[HERO_INDEX].size());
    let logo = snapshot_rect(screen, [26.0, 89.5, 436.0, 245.5]);
    let [w, h] = textures[LOGO_INDEX].size();
    let scale = (logo.width() / w as f32).min(logo.height() / h as f32);
    p.image(
        crate::fixture::id(LOGO_INDEX),
        Rect::from_center_size(logo.center(), vec2(w as f32, h as f32) * scale),
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
        Color32::WHITE,
    );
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
