//! Offline Installed/Recent capture state. No live account or clock access.
use crate::{
    CaptureCanvas,
    scene::{GlyphFamily, GlyphStyle, SteamGlyph, paint_glyph, snapshot_scale},
    steam_skin::SpPalette,
};
use egui::{Align2, Color32, FontFamily, FontId, Painter, Rect, Stroke, pos2, vec2};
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
    Installed,
    UpdatePending,
    DeckVerified,
    DeckPlayable,
    DeckUnsupported,
}

impl Badge {
    fn is_deck(self) -> bool {
        matches!(self, Self::DeckVerified | Self::DeckPlayable | Self::DeckUnsupported)
    }
}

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
            || matches!(state.focused_badges, [Some(a), Some(b)] if a.is_deck() == b.is_deck())
        {
            return Err("unverified or mismatched sanitized Library capture state".into());
        }
        Ok(Self { counts: state.counts, recent_dates: state.recent_dates,
            focused_badges: state.focused_badges })
    }

    pub(crate) fn missing_sources(self) -> impl Iterator<Item = &'static str> {
        [
            (self.counts.contains(&None), "library.grid.default: category counts not fully staged"),
            (self.recent_dates.contains(&None), "library.grid.default: Recent date labels not fully staged"),
            (self.focused_badges.contains(&None), "library.grid.default AppID 553420: focused badge semantics not fully staged"),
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

pub(crate) fn paint_focused_badges(p: &Painter, card: Rect, s: f32, state: LibraryCapture) {
    // Confirmed DOM shell (53.5x26.5), but never infer the two SVG meanings.
    let shell = Rect::from_min_size(card.right_bottom() - vec2(58.*s,30.5*s),vec2(53.5*s,26.5*s));
    p.rect_filled(shell, (shell.height()/2.).round() as u8, Color32::from_black_alpha(179));
    for (index,badge) in state.focused_badges.into_iter().enumerate() {
        let Some(badge) = badge else { continue; };
        let center = shell.left_center() + vec2((16.5+24.5*index as f32)*s,0.);
        let r = 8.*s;
        let stroke = Stroke::new(1.5*s,SpPalette::FOCUS_INK);
        match badge {
            Badge::Installed => { p.circle_filled(center, r*0.36, SpPalette::HIGH_EMPHASIS); }
            Badge::UpdatePending => {
                let st=Stroke::new(1.5*s,SpPalette::BLUE_8);
                p.line_segment([center-vec2(0.,r*0.6),center+vec2(0.,r*0.5)],st);
                for dx in [-0.5,0.5] {
                    p.line_segment([center+vec2(dx*r,0.),center+vec2(0.,r*0.5)],st);
                }
            }
            Badge::DeckVerified => {
                p.circle_filled(center,r,SpPalette::PLAY_GREEN);
                let mid=center+vec2(-0.1*r,0.35*r);
                p.line_segment([center+vec2(-0.5*r,0.),mid],stroke);
                p.line_segment([mid,center+vec2(0.5*r,-0.35*r)],stroke);
            }
            Badge::DeckPlayable => {
                p.circle_filled(center,r,SpPalette::AMBER);
                p.circle_filled(center-vec2(0.,r*0.35),r*0.15,SpPalette::FOCUS_INK);
                p.line_segment([center,center+vec2(0.,r*0.45)],stroke);
            }
            Badge::DeckUnsupported => {
                p.circle_filled(center,r,SpPalette::GREYNEUTRAL_10);
                p.circle_stroke(center,r*0.52,stroke);
                p.line_segment([center+vec2(-0.36*r,0.36*r),center+vec2(0.36*r,-0.36*r)],stroke);
            }
        }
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
        assert_eq!(state,LibraryCapture::default());
        assert_eq!(state.missing_sources().count(),3);
        assert!(state.counts.iter().all(Option::is_none));
        assert!(state.recent_dates.iter().all(Option::is_none));
        assert!(state.focused_badges.iter().all(Option::is_none));
    }
    #[test]
    fn verified_state_is_exact_grid_focus_and_sanitized() {
        let mut v=sample();
        v["counts"]=serde_json::json!([null,100,42,null,null,null,null]);
        v["recent_dates"]=serde_json::json!([{"kind":"calendar","month":2,"day":29},
            null,null,null,null,null,null,null,null,null,null,null]);
        v["focused_badges"]=serde_json::json!(["installed","deck_verified"]);
        let s=read(&v).unwrap();
        assert_eq!(s.counts[2],Some(42));
        assert_eq!(s.recent_dates[0].unwrap().label(Lang::SimplifiedChinese),"2\u{6708}29\u{65e5}");
        assert_eq!(s.focused_badges[1],Some(Badge::DeckVerified));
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
        assert_eq!([222.5-58.,413.-30.5],[164.5,382.5]);
    }
}
