//! Offline Installed/Recent capture state. No live account or clock access.
use crate::{
    CaptureCanvas, FixtureTexture, atlas::TexturePixels,
    scene::{GlyphFamily, SteamGlyph, library_backplate_paint as gallery, snapshot_scale},
};
use egui::{Painter, Rect};
#[cfg(test)]
use egui::{Color32, pos2, vec2};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use std::error::Error;

pub(crate) const GRID: [u32; 12] =
    [553420, 3405340, 70300, 210970, 460950, 736260, 551730, 653530, 3447040, 4017880, 775500, 1799840];
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    SteamOsCompatible,
    AllGames,
    Installed,
    Favorites,
    Collections,
    NonSteam,
    Soundtracks,
}

// This capture's first tab is SteamOS compatibility, not Great On Deck.
// Count slots follow the same explicit identities as the localized rail.
const TABS: [Category; 7] = [Category::SteamOsCompatible, Category::AllGames,
    Category::Installed, Category::Favorites, Category::Collections, Category::NonSteam,
    Category::Soundtracks];

impl Category {
    fn rail_category(self) -> gallery::RecentRailCategory {
        use gallery::RecentRailCategory as C;
        match self {
            Self::SteamOsCompatible => C::SteamOsCompatible,
            Self::AllGames => C::AllGames,
            Self::Installed => C::Installed,
            Self::Favorites => C::Favorites,
            Self::Collections => C::Collections,
            Self::NonSteam => C::NonSteam,
            Self::Soundtracks => C::Soundtracks,
        }
    }

    fn label(self, lang: Lang) -> String {
        // Exact public LibraryTab_* values in steamui_schinese-json.js and
        // the captured tab DOM; do not substitute Aurora's generic labels.
        if lang == Lang::SimplifiedChinese {
            return match self {
                Self::SteamOsCompatible => "\u{517c}\u{5bb9} SteamOS",
                Self::AllGames => "\u{6240}\u{6709}\u{6e38}\u{620f}",
                Self::Installed => "\u{5df2}\u{5b89}\u{88c5}",
                Self::Favorites => "\u{6536}\u{85cf}",
                Self::Collections => "\u{5408}\u{96c6}",
                Self::NonSteam => "\u{975e} Steam",
                Self::Soundtracks => "\u{539f}\u{58f0}\u{97f3}\u{8f68}",
            }.into();
        }
        tr_for_language(lang, match self {
            Self::SteamOsCompatible => "SteamOS Compatible",
            Self::AllGames => "All Games",
            Self::Installed => "Installed",
            Self::Favorites => "Favorites",
            Self::Collections => "Collections",
            Self::NonSteam => "Non-Steam",
            Self::Soundtracks => "Soundtracks",
        }).into()
    }
}
pub(crate) fn matches_grid(locale: &str, appids: &[u32; 12]) -> bool {
    locale == "zh-CN" && *appids == GRID
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryCapture {
    counts: [Option<u32>; 7],
    recent_dates: [Option<RecentDate>; 12],
    corner_badge_counts: [Option<u8>; 12],
    focused_badges: [Option<Badge>; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RecentDate {
    Today,
    Yesterday,
    Calendar { year: Option<u16>, month: u8, day: u8 },
}

impl RecentDate {
    fn valid(self) -> bool {
        match self {
            Self::Today | Self::Yesterday => true,
            Self::Calendar { year, month, day } => {
                if year.is_some_and(|y| !(1970..=2100).contains(&y)) { return false; }
                let max = match month {
                    1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                    4 | 6 | 9 | 11 => 30,
                    2 if year.is_none_or(|y| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)) => 29,
                    2 => 28,
                    _ => 0,
                };
                day > 0 && day <= max
            }
        }
    }

    fn label(self, language: Lang) -> String {
        match self {
            Self::Today => tr_for_language(language, "Today").into(),
            Self::Yesterday => tr_for_language(language, "Yesterday").into(),
            Self::Calendar { year, month, day } => {
                if language == Lang::SimplifiedChinese {
                    match year {
                        Some(year) => format!("{year}\u{5e74}{month}\u{6708}{day}\u{65e5}"),
                        None => format!("{month}\u{6708}{day}\u{65e5}"),
                    }
                } else {
                    let key = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"]
                        [usize::from(month - 1)];
                    let month = tr_for_language(language, key);
                    match year {
                        Some(year) => format!("{day} {month} {year}"),
                        None => format!("{day} {month}"),
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Badge {
    ControllerFull,
    SteamOsCompatible,
}

// Capture's first card is TUNIC. The public static SteamUI component
// SteamDeckCompatInfo (module 41558, z/GT) renders controller support and
// the SteamOS category (T -> ZjT). DOM node 64 is 21x21, #199fff; this
// exactly identifies SteamOSCompatCompatible, not Deck Verified/Installed.
// The left white SVG matches public generic FullController, not a controller
// model or live input state; static candidates and the isolated captured glyph
// were compared at the same DPR/coverage (full .8225, next best .6223).
const CAPTURED_RIGHT_BADGE: Badge = Badge::SteamOsCompatible;
const CAPTURED_LEFT_BADGE: Badge = Badge::ControllerFull;
const CAPTURED_BADGES: [Option<Badge>; 2] = [Some(CAPTURED_LEFT_BADGE), Some(CAPTURED_RIGHT_BADGE)];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StagedLibraryState {
    schema_version: u32,
    sanitized: bool,
    locale: String,
    tab: String,
    sort: String,
    focused_appid: u32,
    grid_appids: [u32; 12],
    #[serde(default)]
    count_categories: Option<[Category; 7]>,
    #[serde(default)]
    counts: [Option<u32>; 7],
    #[serde(default)]
    recent_dates: [Option<RecentDate>; 12],
    #[serde(default)]
    corner_badge_counts: [Option<u8>; 12],
    #[serde(default)]
    focused_badges: [Option<Badge>; 2],
}

impl LibraryCapture {
    /// Only installed/recent's exact captured grid uses this observed public
    /// compatibility state, never a current account/library lookup.
    pub(crate) fn captured() -> Self {
        Self { focused_badges: CAPTURED_BADGES, ..Self::default() }
    }

    /// This parser is used exclusively after fixture manifest SHA256 verification.
    /// No arbitrary labels, account IDs, raw timestamps or external paths accepted.
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        let state: StagedLibraryState = serde_json::from_slice(bytes)?;
        if state.schema_version != 1 || !state.sanitized
            || !matches_grid(&state.locale, &state.grid_appids)
            || state.tab != "installed" || state.sort != "recent"
            || state.focused_appid != GRID[0]
            // Reject values assigned to unverified category order (notably
            // historical GreatOnDeck vs captured SteamOS compatibility).
            || state.count_categories.is_some_and(|categories| categories != TABS)
            || (state.counts.iter().any(Option::is_some) && state.count_categories != Some(TABS))
            || state.counts.iter().flatten().any(|&n| n > 1_000_000)
            || state.counts[2].is_some_and(|n| n < GRID.len() as u32)
            || state.recent_dates.iter().flatten().any(|d| !d.valid())
            || state.corner_badge_counts.iter().flatten().any(|n| !(2..=99).contains(n))
            // This is FullController + SteamOS compatibility, not a
            // device model or an installation-status/Deck badge pair.
            || state.focused_badges[0].is_some_and(|badge| badge != CAPTURED_LEFT_BADGE)
            || state.focused_badges[1].is_some_and(|badge| badge != CAPTURED_RIGHT_BADGE)
        {
            return Err("unverified or mismatched sanitized Library capture state".into());
        }
        Ok(Self {
            counts: state.counts, recent_dates: state.recent_dates,
            corner_badge_counts: state.corner_badge_counts, focused_badges: CAPTURED_BADGES,
        })
    }

    pub(crate) fn missing_sources(self) -> impl Iterator<Item = &'static str> {
        [
            (self.counts.contains(&None), "library.grid.default: category counts not fully staged"),
            (self.recent_dates.contains(&None), "library.grid.default: Recent date labels not fully staged"),
        ].into_iter().filter_map(|(missing, msg)| missing.then_some(msg))
    }
}


pub(crate) fn paint_rail(p: &Painter, screen: Rect, canvas: CaptureCanvas, lang: Lang, state: LibraryCapture) {
    let s = snapshot_scale(canvas);
    let labels = TABS.map(|category| category.label(lang));
    let tabs = std::array::from_fn(|i| gallery::RailTab {
        category: TABS[i].rail_category(),
        label: &labels[i], count: state.counts[i].map(|count| count as usize),
    });
    gallery::paint_recent_rail(
        p, screen.min, s, tabs, 2, GlyphFamily::Keyboard,
        [SteamGlyph::KeyCap("F6"), SteamGlyph::KeyCap("F7")], |_, _| false,
    );
    gallery::paint_recent_heading(p, screen.min, s, tr_for_language(lang, "Recent"));
}

impl LibraryCapture {
    pub(crate) fn date_label(self, index: usize, lang: Lang) -> Option<String> {
        self.recent_dates.get(index).copied().flatten().map(|date| date.label(lang))
    }

    pub(crate) fn badges(self, index: usize, focused: bool) -> gallery::RecentBadgeState {
        gallery::RecentBadgeState {
            controller_full: focused && self.focused_badges[0] == Some(CAPTURED_LEFT_BADGE),
            steam_os_compatible: focused && self.focused_badges[1] == Some(CAPTURED_RIGHT_BADGE),
            group_count: self.corner_badge_counts.get(index).copied().flatten(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FocusArt {
    pub(crate) capsule: usize,
    pub(crate) glow: usize,
}


pub(crate) fn focus_surfaces(original: &FixtureTexture) -> Option<(FixtureTexture, FixtureTexture)> {
    let source = &original.0;
    let (capsule, glow) = gallery::focus_surfaces(source.size, &source.pixels)?;
    let texture = |image: egui::ColorImage| FixtureTexture(TexturePixels {
        size: image.size, pixels: image.pixels,
    });
    Some((texture(capsule), texture(glow)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gallery::{
        COUNT_RECT, TAB_RECT, LABEL_RECT, compatible_mesh, controller_mesh, recent_rule_mesh,
        recent_rule_rect, focused_badge_shell, left_badge_rect, right_badge_rect,
        STEAMOS_COMPAT_COLOR, CONTROLLER_FULL_COLOR,
    };
    fn sample() -> serde_json::Value {
        serde_json::json!({"schema_version":1, "sanitized":true, "locale":"zh-CN",
            "tab":"installed","sort":"recent","focused_appid":GRID[0],"grid_appids":GRID})
    }
    fn read(v: &serde_json::Value) -> Result<LibraryCapture, Box<dyn Error>> {
        LibraryCapture::read(&serde_json::to_vec(v).unwrap())
    }
    #[test]
    fn counts_are_ungrouped_and_corner_badges_require_sanitized_values() {
        assert_eq!(gallery::count_label(0), "0");
        assert_eq!(gallery::count_label(1050), "1050");
        assert_eq!(gallery::count_label(1_000_000), "1000000");
        let mut v = sample();
        let absent = read(&v).unwrap();
        assert!(absent.counts.iter().all(Option::is_none));
        assert!(absent.corner_badge_counts.iter().all(Option::is_none));
        v["corner_badge_counts"] = serde_json::json!([null,null,null,3,2,null,null,null,null,null,null,null]);
        let verified = read(&v).unwrap();
        assert_eq!(verified.corner_badge_counts[3], Some(3));
        assert_eq!(verified.corner_badge_counts[0], None);
        v["corner_badge_counts"][3] = 1.into();
        assert!(read(&v).is_err());
        v["corner_badge_counts"][3] = 100.into();
        assert!(read(&v).is_err());
    }

    #[test]
    fn same_capsule_focus_material_preserves_premultiplied_coverage() {
        let art = FixtureTexture::synthetic();
        let (focus, glow) = focus_surfaces(&art).unwrap();
        assert_eq!(focus.0.size, art.0.size);
        for (focused, original) in focus.0.pixels.iter().zip(&art.0.pixels) {
            assert_eq!(focused.a(), original.a());
            assert!(focused.r() >= original.r() && focused.r() <= focused.a());
        }
        let [w, h] = glow.0.size;
        assert!(glow.0.pixels[h / 2 * w + w / 2].a() > 180);
        assert_eq!(glow.0.pixels[0], Color32::TRANSPARENT);
        assert!(glow.0.pixels.iter().all(|p| p.r() <= p.a() && p.g() <= p.a() && p.b() <= p.a()));
    }

    #[test]
    fn footer_backdrop_blends_scene_pixels_but_never_changes_the_body() {
        use crate::{HEIGHT, WIDTH};
        let mut frame = vec![255_u8; WIDTH * HEIGHT * 4];
        let midpoint = WIDTH / 2;
        for row in frame.chunks_exact_mut(WIDTH * 4) {
            for p in row[..midpoint * 4].chunks_exact_mut(4) { p[..3].fill(0); }
        }
        let footer = Rect::from_min_max(pos2(0.0, (HEIGHT - 60) as f32), pos2(WIDTH as f32, HEIGHT as f32));
        let before = frame[..(HEIGHT - 60) * WIDTH * 4].to_vec();
        gallery::blur_footer_band(&mut frame, [WIDTH, HEIGHT], footer, 1.42);
        assert_eq!(&frame[..before.len()], &before);
        let at = ((HEIGHT - 1) * WIDTH + midpoint) * 4;
        assert!((64..=192).contains(&frame[at]));
        assert_eq!(frame[at + 3], 255);
    }

    #[test]
    fn unknown_fields_are_not_inferred_from_visible_rows() {
        let state=read(&sample()).unwrap();
        assert_eq!(state,LibraryCapture::captured());
        assert_eq!(state.missing_sources().count(),2);
        assert!(state.counts.iter().all(Option::is_none));
        assert!(state.recent_dates.iter().all(Option::is_none));
        assert_eq!(state.focused_badges, CAPTURED_BADGES);
    }
    #[test]
    fn verified_state_is_exact_grid_focus_and_sanitized() {
        let mut v=sample();
        v["counts"]=serde_json::json!([null,100,42,null,null,null,null]);
        assert!(read(&v).is_err(), "counts require category identities");
        v["count_categories"]=serde_json::json!(["great_on_deck","all_games","installed","favorites","collections","non_steam","soundtracks"]);
        assert!(read(&v).is_err(), "Deck count does not belong in SteamOS tab");
        v["count_categories"]=serde_json::json!(["steam_os_compatible","all_games","installed","favorites","collections","non_steam","soundtracks"]);
        v["recent_dates"]=serde_json::json!([{"kind":"calendar","month":2,"day":29},
            null,null,null,null,null,null,null,null,null,null,null]);
        v["focused_badges"]=serde_json::json!(["installed","deck_verified"]);
        assert!(read(&v).is_err());
        v["focused_badges"]=serde_json::json!(["steam_os_compatible",null]);
        assert!(read(&v).is_err());
        v["focused_badges"]=serde_json::json!(["controller_full","steam_os_compatible"]);
        let s=read(&v).unwrap();
        assert_eq!(s.counts[2],Some(42));
        assert_eq!(s.recent_dates[0].unwrap().label(Lang::SimplifiedChinese),"2\u{6708}29\u{65e5}");
        assert_eq!(s.focused_badges, CAPTURED_BADGES);
        v["focused_badges"]=serde_json::json!(["controller_full","controller_full"]);
        assert!(read(&v).is_err());
        v["focused_badges"]=serde_json::json!([null,null]);
        assert_eq!(read(&v).unwrap().focused_badges, CAPTURED_BADGES);
        v["recent_dates"][0]["day"]=30.into();
        assert!(read(&v).is_err());
        v["recent_dates"][0]["day"]=29.into();
        v["focused_appid"]=70300.into();
        assert!(read(&v).is_err());
        v["focused_appid"]=GRID[0].into();
        v["sanitized"]=false.into();
        assert!(read(&v).is_err());
        v["sanitized"]=true.into();
        v["account"]=serde_json::json!("not allowed");
        assert!(read(&v).is_err());
    }
    #[test]
    fn captured_semantic_categories_and_recent_rule_match_source() {
        assert_eq!(TABS.map(|tab| tab.label(Lang::SimplifiedChinese)), [
            "\u{517c}\u{5bb9} SteamOS", "\u{6240}\u{6709}\u{6e38}\u{620f}", "\u{5df2}\u{5b89}\u{88c5}",
            "\u{6536}\u{85cf}", "\u{5408}\u{96c6}", "\u{975e} Steam", "\u{539f}\u{58f0}\u{97f3}\u{8f68}",
        ].map(str::to_owned));
        let screen = Rect::from_min_size(pos2(0.,0.), vec2(1353.5,761.5));
        let rule = recent_rule_rect(screen.min, 1.);
        assert_eq!(rule, Rect::from_min_size(pos2(76.,120.75),vec2(1265.5,1.)));
        let mesh = recent_rule_mesh(rule);
        assert!(mesh.is_valid());
        assert_eq!(mesh.vertices[0].color, Color32::from_rgba_unmultiplied(126,102,102,51));
        assert_eq!(mesh.vertices[1].color, Color32::TRANSPARENT);
        assert_eq!(mesh.vertices[2].pos, rule.right_bottom());
    }

    #[test]
    fn captured_structure_reserves_categories_and_keeps_the_focus_badge_inset() {
        for i in 0..7 {
            assert!(LABEL_RECT[i][0] >= TAB_RECT[i][0]);
            assert!(COUNT_RECT[i][0] + COUNT_RECT[i][2] <= TAB_RECT[i][0]+TAB_RECT[i][2]);
            assert!(COUNT_RECT[i][0] >= LABEL_RECT[i][0]+LABEL_RECT[i][2]);
        }
        assert_eq!(TAB_RECT[2],[572.5,52.,100.5,34.]);
        let card = Rect::from_min_size(pos2(41.5, 141.5), vec2(181., 271.5));
        let shell = focused_badge_shell(card, 1.);
        assert_eq!(shell, Rect::from_min_size(pos2(164.5,382.5),vec2(53.5,26.5)));
        assert_eq!(left_badge_rect(shell,1.), Rect::from_min_size(pos2(169.,384.5),vec2(24.,22.)));
        assert_eq!(right_badge_rect(shell,1.),Rect::from_min_size(pos2(195.,385.),vec2(21.,21.)));
    }
    #[test]
    fn full_controller_mesh_preserves_square_viewbox_and_holes() {
        let mesh = controller_mesh(Rect::from_min_size(pos2(0., 0.), vec2(36., 36.)));
        assert!(mesh.is_valid() && !mesh.indices.is_empty());
        assert!(mesh.vertices.iter().all(|v| v.color == CONTROLLER_FULL_COLOR));
        let covered = |x: f32, y: f32| mesh.indices.chunks_exact(3).any(|idx| {
            let [a,b,c] = [idx[0],idx[1],idx[2]].map(|i| mesh.vertices[i as usize].pos);
            let cross = |a: egui::Pos2, b: egui::Pos2| (b.x-a.x)*(y-a.y)-(b.y-a.y)*(x-a.x);
            let area = (b.x-a.x)*(c.y-a.y)-(b.y-a.y)*(c.x-a.x);
            let signs = [cross(a,b),cross(b,c),cross(c,a)];
            area.abs() > 0.00001 && (signs.iter().all(|&v| v >= -0.00001) || signs.iter().all(|&v| v <= 0.00001))
        });
        assert!(covered(18., 12.));
        assert!(!covered(8.4, 12.4)); // analog hole is actual SVG transparency
        assert!(!covered(0., 0.));
        let wide = controller_mesh(Rect::from_min_size(pos2(0., 0.), vec2(24.,22.)));
        assert!(wide.vertices.iter().all(|v| v.pos.x >= 0.99 && v.pos.x <= 23.01));
    }

    #[test]
    fn compatible_blue_icon_has_real_transparent_check() {
        let mesh = compatible_mesh(Rect::from_min_size(pos2(0., 0.), vec2(20., 20.)));
        assert!(mesh.is_valid() && !mesh.indices.is_empty());
        assert!(mesh.vertices.iter().all(|v| v.color == STEAMOS_COMPAT_COLOR));
        let covered = |x: f32, y: f32| mesh.indices.chunks_exact(3).any(|idx| {
            let [a,b,c] = [idx[0],idx[1],idx[2]].map(|i| mesh.vertices[i as usize].pos);
            let cross = |a: egui::Pos2, b: egui::Pos2| (b.x-a.x)*(y-a.y)-(b.y-a.y)*(x-a.x);
            let area = (b.x-a.x)*(c.y-a.y)-(b.y-a.y)*(c.x-a.x);
            let signs = [cross(a,b),cross(b,c),cross(c,a)];
            area.abs() > 0.00001 && (signs.iter().all(|&v| v >= -0.00001) || signs.iter().all(|&v| v <= 0.00001))
        });
        assert!(covered(10., 3.));
        assert!(!covered(8.3, 13.6)); // inside the public SVG check cutout
        assert!(!covered(0., 0.));
    }
}
