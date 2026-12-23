//! Offline Installed/Recent capture state. No live account or clock access.
use crate::{
    CaptureCanvas,
    scene::{GlyphFamily, GlyphStyle, SteamGlyph, paint_glyph, snapshot_scale},
    steam_skin::SpPalette,
};
use egui::{Align2, Color32, FontFamily, FontId, Mesh, Painter, Rect, pos2, vec2};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use std::error::Error;

pub(crate) const GRID: [u32; 12] =
    [553420, 3405340, 70300, 210970, 460950, 736260, 551730, 653530, 3447040, 4017880, 775500, 1799840];
const TABS: [&str; 7] = [
    "Great On Deck", "All Games", "Installed", "Favorites", "Collections", "Non-Steam", "Soundtracks",
];
// Capture DOM geometry, not measured from image-diff fitting. Count slots stay
// reserved even when their values were not staged.
const TAB_RECT: [[f32; 4]; 7] = [
    [275.,52.,163.5,34.], [440.5,52.,130.,34.], [572.5,52.,100.5,34.],
    [675.,52.,88.5,34.], [765.5,52.,81.5,34.], [849.,52.,114.5,34.],
    [965.5,52.,113.5,34.],
];
const LABEL_RECT: [[f32; 4]; 7] = [
    [291.,60.,90.,18.5], [456.5,60.,50.,18.5], [588.5,60.,37.5,18.5],
    [691.,60.,25.,18.5], [781.5,60.,25.,18.5], [865.,60.,59.5,18.5],
    [981.5,60.,50.,18.5],
];
const COUNT_RECT: [[f32; 4]; 7] = [
    [388.5,60.5,33.5,17.], [514.5,60.5,40.,17.], [634.,60.5,23.,17.],
    [724.,60.5,23.5,17.], [814.5,60.5,16.5,17.], [933.,60.5,15.,17.],
    [1039.5,60.5,24.,17.],
];

pub(crate) fn matches_grid(locale: &str, appids: &[u32; 12]) -> bool {
    locale == "zh-CN" && *appids == GRID
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryCapture {
    counts: [Option<u32>; 7],
    recent_dates: [Option<RecentDate>; 12],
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
const STEAMOS_COMPAT_COLOR: Color32 = Color32::from_rgb(25, 159, 255);
const CAPTURED_RIGHT_BADGE: Badge = Badge::SteamOsCompatible;
const CAPTURED_LEFT_BADGE: Badge = Badge::ControllerFull;
const CONTROLLER_FULL_COLOR: Color32 = Color32::from_rgb(220, 222, 223);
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
    counts: [Option<u32>; 7],
    #[serde(default)]
    recent_dates: [Option<RecentDate>; 12],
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
            || state.counts.iter().flatten().any(|&n| n > 1_000_000)
            || state.counts[2].is_some_and(|n| n < GRID.len() as u32)
            || state.recent_dates.iter().flatten().any(|d| !d.valid())
            // This is FullController + SteamOS compatibility, not a
            // device model or an installation-status/Deck badge pair.
            || state.focused_badges[0].is_some_and(|badge| badge != CAPTURED_LEFT_BADGE)
            || state.focused_badges[1].is_some_and(|badge| badge != CAPTURED_RIGHT_BADGE)
        {
            return Err("unverified or mismatched sanitized Library capture state".into());
        }
        Ok(Self { counts: state.counts, recent_dates: state.recent_dates,
            focused_badges: CAPTURED_BADGES })
    }

    pub(crate) fn missing_sources(self) -> impl Iterator<Item = &'static str> {
        [
            (self.counts.contains(&None), "library.grid.default: category counts not fully staged"),
            (self.recent_dates.contains(&None), "library.grid.default: Recent date labels not fully staged"),
        ].into_iter().filter_map(|(missing, msg)| missing.then_some(msg))
    }
}

fn rect(screen: Rect, s: f32, [x,y,w,h]: [f32;4]) -> Rect {
    Rect::from_min_size(screen.min + vec2(x*s,y*s),vec2(w*s,h*s))
}

pub(crate) fn paint_rail(p: &Painter, screen: Rect, canvas: CaptureCanvas, lang: Lang, state: LibraryCapture) {
    let s = snapshot_scale(canvas);
    let bold = FontId::new(12. * s, FontFamily::Name("bold".into()));
    // F6/F7 and absolute flanks are observed in this capture, not Q/E.
    for (bounds,key) in [([38.,58.5,27.,20.5],"F6"),([1289.5,58.5,26.,20.5],"F7")] {
        paint_glyph(p,rect(screen,s,bounds),SteamGlyph::KeyCap(key),GlyphFamily::Keyboard,GlyphStyle::FooterLight,s);
    }
    for (i,key) in TABS.iter().enumerate() {
        let pill = rect(screen,s,TAB_RECT[i]);
        if i == 2 {
            p.rect_filled(pill, (pill.height()/2.).round() as u8, SpPalette::SURFACE_TRANSLUCENT_15);
        }
        let label = rect(screen,s,LABEL_RECT[i]);
        let ink = if i == 2 { Color32::WHITE } else { Color32::from_rgb(220,222,223) };
        p.with_clip_rect(label.intersect(pill).intersect(p.clip_rect())).text(label.left_center(), Align2::LEFT_CENTER,
            tr_for_language(lang,key).to_uppercase(),bold.clone(),ink);
        if let Some(count) = state.counts[i] {
            let slot = rect(screen,s,COUNT_RECT[i]);
            p.with_clip_rect(slot.intersect(pill).intersect(p.clip_rect())).text(slot.left_center(),Align2::LEFT_CENTER,
                count.to_string(),bold.clone(),Color32::from_rgb(139,146,154));
        }
    }
    let recent = rect(screen,s,[38.,112.,1277.5,18.5]);
    p.text(recent.left_center(),Align2::LEFT_CENTER,tr_for_language(lang,"Recent"),
        FontId::proportional(12.*s),Color32::from_white_alpha(153));
}

pub(crate) fn paint_date(p: &Painter, date_rect: Rect, index: usize, s: f32, lang: Lang, state: LibraryCapture) {
    if let Some(date) = state.recent_dates.get(index).copied().flatten() {
        p.with_clip_rect(date_rect.intersect(p.clip_rect())).text(date_rect.center(),
            Align2::CENTER_CENTER,date.label(lang),FontId::proportional(12.*s),Color32::WHITE);
    }
}

fn focused_badge_shell(card: Rect, s: f32) -> Rect {
    Rect::from_min_size(card.right_bottom() - vec2(58. * s, 30.5 * s), vec2(53.5 * s, 26.5 * s))
}

fn left_badge_rect(shell: Rect, s: f32) -> Rect {
    Rect::from_min_size(shell.min + vec2(4.5 * s, 2. * s), vec2(24. * s, 22. * s))
}

fn right_badge_rect(shell: Rect, s: f32) -> Rect {
    Rect::from_min_size(shell.min + vec2(30.5 * s, 2.5 * s), vec2(21. * s, 21. * s))
}

// SteamUI's compatible icon is a radius-9 circle with a transparent check
// cutout in a 20x20 viewBox. Even-odd strips preserve that actual cutout over
// the translucent badge shell instead of painting opaque check pixels.
fn compatible_mesh(rect: Rect) -> Mesh {
    const CHECK: [[f32; 2]; 6] = [
        [8.33342, 11.9222], [14.4945, 5.76667], [16.4556, 7.72779],
        [8.33342, 15.8556], [3.26675, 10.7833], [5.22786, 8.82223],
    ];
    let circle: Vec<[f32; 2]> = (0..64).map(|i| {
        let a = i as f32 * std::f32::consts::TAU / 64.;
        [10. + 9. * a.cos(), 10. + 9. * a.sin()]
    }).collect();
    let contours: [&[[f32; 2]]; 2] = [&circle, &CHECK];
    even_odd_mesh(rect, 20., &contours, STEAMOS_COMPAT_COLOR)
}

fn controller_mesh(rect: Rect) -> Mesh {
    // The captured SVG is 24x22 CSS and the real viewBox is square.
    // Default SVG preserveAspectRatio xMidYMid meet keeps the source ratio.
    let side = rect.width().min(rect.height());
    let square = Rect::from_center_size(rect.center(), vec2(side, side));
    even_odd_mesh(square, 36., crate::controller_full::CONTOURS, CONTROLLER_FULL_COLOR)
}

fn even_odd_mesh(rect: Rect, viewbox: f32, contours: &[&[[f32; 2]]], color: Color32) -> Mesh {
    let mut levels: Vec<f32> = contours.iter().flat_map(|p| p.iter().map(|v| v[1])).collect();
    levels.sort_by(f32::total_cmp);
    levels.dedup_by(|a, b| (*a - *b).abs() < 0.0001);
    let x_at = |edge: ([f32; 2], [f32; 2]), y: f32| {
        let (a, b) = edge;
        a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]))
    };
    let mut mesh = Mesh::default();
    for interval in levels.windows(2) {
        let (lo, hi) = (interval[0], interval[1]);
        let mid = (lo + hi) * 0.5;
        let mut crossing = Vec::new();
        for contour in contours {
            for i in 0..contour.len() {
                let (a, b) = (contour[i], contour[(i + 1) % contour.len()]);
                if mid > a[1].min(b[1]) && mid < a[1].max(b[1]) {
                    crossing.push((a, b));
                }
            }
        }
        crossing.sort_by(|a, b| x_at(*a, mid).total_cmp(&x_at(*b, mid)));
        for pair in crossing.chunks_exact(2) {
            let base = mesh.vertices.len() as u32;
            for (x, y) in [(x_at(pair[0], lo), lo), (x_at(pair[1], lo), lo),
                (x_at(pair[1], hi), hi), (x_at(pair[0], hi), hi)] {
                mesh.colored_vertex(rect.min + vec2(x * rect.width() / viewbox, y * rect.height() / viewbox),
                    color);
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
    }
    mesh
}

pub(crate) fn paint_focused_badges(p: &Painter, card: Rect, s: f32, state: LibraryCapture) {
    let shell = focused_badge_shell(card, s);
    p.rect_filled(shell, (shell.height() / 2.).round() as u8, Color32::from_black_alpha(179));
    if state.focused_badges[0] == Some(CAPTURED_LEFT_BADGE) {
        p.add(controller_mesh(left_badge_rect(shell, s)));
    }
    if state.focused_badges[1] == Some(CAPTURED_RIGHT_BADGE) {
        p.add(compatible_mesh(right_badge_rect(shell, s)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> serde_json::Value {
        serde_json::json!({"schema_version":1, "sanitized":true, "locale":"zh-CN",
            "tab":"installed","sort":"recent","focused_appid":GRID[0],"grid_appids":GRID})
    }
    fn read(v: &serde_json::Value) -> Result<LibraryCapture, Box<dyn Error>> {
        LibraryCapture::read(&serde_json::to_vec(v).unwrap())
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
