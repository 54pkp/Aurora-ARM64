//! Offline Installed/Recent capture state. No live account or clock access.
use crate::{
    CaptureCanvas, FixtureTexture, atlas::TexturePixels,
    scene::{GlyphFamily, GlyphStyle, SteamGlyph, paint_glyph, snapshot_scale},
    steam_skin::SpPalette,
};
use egui::{Align2, Color32, FontFamily, FontId, Mesh, Painter, Rect, text::{LayoutJob, TextFormat}, vec2};
#[cfg(test)]
use egui::pos2;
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

fn rect(screen: Rect, s: f32, [x,y,w,h]: [f32;4]) -> Rect {
    Rect::from_min_size(screen.min + vec2(x*s,y*s),vec2(w*s,h*s))
}

fn capture_count(count: u32) -> String {
    // The seven observed SteamUI cells use ungrouped decimal, not a
    // hard-coded library inventory or formatting borrowed from another page.
    count.to_string()
}

fn paint_tracked_text(p: &Painter, bounds: Rect, label: &str, font: FontId, tracking: f32, ink: Color32) {
    let mut job = LayoutJob::default();
    job.append(label, 0., TextFormat { font_id: font, color: ink,
        extra_letter_spacing: tracking, ..Default::default() });
    let galley = p.layout_job(job);
    let origin = Align2::LEFT_CENTER.anchor_size(bounds.left_center(), galley.size()).min;
    p.with_clip_rect(bounds.intersect(p.clip_rect())).galley(origin, galley, ink);
}

fn recent_rule_rect(screen: Rect, s: f32) -> Rect {
    // AppGridSectionHeader is [12,102,1329.5,38.5], label [38,112,28,18.5].
    // Public CSS Rule: margin-inline-start 10px, flex-grow 1, height 1px,
    // align-self center. Captured rule is visible at physical rows 171-172.
    rect(screen, s, [76., 120.75, 1265.5, 1.])
}

fn recent_rule_mesh(bounds: Rect) -> Mesh {
    let mut mesh = Mesh::default();
    let start = Color32::from_rgba_unmultiplied(126, 102, 102, 51);
    mesh.colored_vertex(bounds.left_top(), start);
    mesh.colored_vertex(bounds.right_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(bounds.right_bottom(), Color32::TRANSPARENT);
    mesh.colored_vertex(bounds.left_bottom(), start);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh
}

pub(crate) fn paint_rail(p: &Painter, screen: Rect, canvas: CaptureCanvas, lang: Lang, state: LibraryCapture) {
    let s = snapshot_scale(canvas);
    let bold = FontId::new(12. * s, FontFamily::Name("bold".into()));
    // F6/F7 and absolute flanks are observed in this capture, not Q/E.
    for (bounds,key) in [([38.,58.5,27.,20.5],"F6"),([1289.5,58.5,26.,20.5],"F7")] {
        paint_glyph(p,rect(screen,s,bounds),SteamGlyph::KeyCap(key),GlyphFamily::Keyboard,GlyphStyle::FooterLight,s);
    }
    for (i,category) in TABS.into_iter().enumerate() {
        let pill = rect(screen,s,TAB_RECT[i]);
        if i == 2 {
            p.rect_filled(pill, (pill.height()/2.).round() as u8, SpPalette::SURFACE_TRANSLUCENT_15);
        }
        let label = rect(screen,s,LABEL_RECT[i]);
        let ink = if i == 2 { Color32::WHITE } else { Color32::from_rgb(220,222,223) };
        // The source applies uppercase and .5 CSS px tracking to tab text.
        // Semantic labels above are preserved before CSS casing is applied.
        paint_tracked_text(&p.with_clip_rect(pill.intersect(p.clip_rect())), label,
            &category.label(lang).to_uppercase(), bold.clone(), 0.5 * s, ink);
        if let Some(count) = state.counts[i] {
            let slot = rect(screen,s,COUNT_RECT[i]);
            paint_tracked_text(&p.with_clip_rect(pill.intersect(p.clip_rect())), slot,
                &capture_count(count), bold.clone(), 0.5 * s, Color32::from_rgb(139,146,154));
        }
    }
    let recent = rect(screen,s,[38.,112.,28.,18.5]);
    paint_tracked_text(p, recent, &tr_for_language(lang, "Recent").to_uppercase(),
        FontId::proportional(12. * s), 2. * s, Color32::from_white_alpha(153));
    p.add(recent_rule_mesh(recent_rule_rect(screen, s)));
}

pub(crate) fn date_label(index: usize, lang: Lang, state: LibraryCapture) -> Option<String> {
    state.recent_dates.get(index).copied().flatten().map(|date| date.label(lang))
}

pub(crate) fn paint_corner_count(
    p: &Painter, card: Rect, index: usize, s: f32, state: LibraryCapture,
) {
    let Some(count) = state.corner_badge_counts.get(index).copied().flatten() else { return };
    let center = card.left_bottom() + vec2((4.0 + 11.75) * s, -(4.0 + 11.75) * s);
    let ink = Color32::from_rgb(220, 222, 223);
    let p = p.with_clip_rect(card.intersect(p.clip_rect()));
    p.circle(center, 11.75 * s, Color32::from_black_alpha(77), egui::Stroke::new(0.704225 * s, ink));
    p.text(center, Align2::CENTER_CENTER, count.to_string(), FontId::proportional(14.0 * s), ink);
}

#[derive(Clone, Copy)]
pub(crate) struct FocusArt {
    pub(crate) capsule: usize,
    pub(crate) glow: usize,
}

// The stock Library focus sheen settles on the white 20% stop at opacity .8.
// Overlay with white is min(2C, 1), not a flat tint or extra artwork.
fn settled_sheen(p: Color32) -> Color32 {
    let alpha = f64::from(p.a());
    let lift = |v: u8| {
        let v = f64::from(v);
        (0.84 * v + 0.16 * (v * 2.0).min(alpha)).round() as u8
    };
    Color32::from_rgba_premultiplied(lift(p.r()), lift(p.g()), lift(p.b()), p.a())
}

const GLOW_BLUR_CSS: f32 = 50.0;
const GLOW_SAMPLE_CSS: f32 = 4.0;
const GLOW_PADDING_CSS: f32 = 3.0 * GLOW_BLUR_CSS;

pub(crate) fn focus_glow_rect(resting_card: Rect, s: f32) -> Rect {
    // CSS translateY(20%) scale(.8) transforms the resting portrait as a unit.
    Rect::from_center_size(
        resting_card.center() + vec2(0.0, 0.2 * resting_card.height()),
        resting_card.size() * 0.8,
    ).expand(GLOW_PADDING_CSS * s)
}

fn separable_glow(source: &TexturePixels) -> TexturePixels {
    // One low-frequency premultiplied material sample per 4 CSS px.
    // The input's 2:3 aspect is retained; no reference or output frame pixels.
    const ART_W: usize = 34;
    const ART_H: usize = 52;
    const PAD: usize = 38;
    const W: usize = ART_W + 2 * PAD;
    const H: usize = ART_H + 2 * PAD;
    let mut src = vec![[0.0; 4]; W * H];
    for y in 0..ART_H {
        for x in 0..ART_W {
            let u = (x as f32 + 0.5) / ART_W as f32;
            let v = (y as f32 + 0.5) / ART_H as f32;
            let c = source.sample(egui::pos2(u, v));
            // CSS saturate(3) then brightness(2). Premultiplied channels keep
            // the color kernel and coverage consistent at the image boundary.
            let luma = 0.213 * c[0] + 0.715 * c[1] + 0.072 * c[2];
            src[(y + PAD) * W + x + PAD] = [
                (2.0 * (luma + 3.0 * (c[0] - luma))).clamp(0.0, c[3]),
                (2.0 * (luma + 3.0 * (c[1] - luma))).clamp(0.0, c[3]),
                (2.0 * (luma + 3.0 * (c[2] - luma))).clamp(0.0, c[3]),
                c[3],
            ];
        }
    }
    let sigma = f64::from(GLOW_BLUR_CSS / GLOW_SAMPLE_CSS);
    let radius = (3.0 * sigma).ceil() as isize;
    let mut weights: Vec<_> = (-radius..=radius)
        .map(|i| (-0.5 * (i as f64 / sigma).powi(2)).exp()).collect();
    let total: f64 = weights.iter().sum();
    weights.iter_mut().for_each(|n| *n /= total);
    let pass = |input: &[[f64; 4]], x_axis| {
        let mut output = vec![[0.0; 4]; W * H];
        for y in 0..H {
            for x in 0..W {
                for (k, weight) in weights.iter().enumerate() {
                    let offset = k as isize - radius;
                    let (sx, sy) = if x_axis {
                        (x as isize + offset, y as isize)
                    } else {
                        (x as isize, y as isize + offset)
                    };
                    if sx >= 0 && sy >= 0 && sx < W as isize && sy < H as isize {
                        let pixel = input[sy as usize * W + sx as usize];
                        for (out, value) in output[y * W + x].iter_mut().zip(pixel) {
                            *out += value * weight;
                        }
                    }
                }
            }
        }
        output
    };
    let pixels = pass(&pass(&src, true), false).into_iter().map(|px| {
        let [r, g, b, a] = px.map(|v| v.round().clamp(0.0, 255.0) as u8);
        Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a)
    }).collect();
    TexturePixels { size: [W, H], pixels }
}

pub(crate) fn focus_surfaces(original: &FixtureTexture) -> (FixtureTexture, FixtureTexture) {
    let source = &original.0;
    let capsule = FixtureTexture(TexturePixels {
        size: source.size,
        pixels: source.pixels.iter().copied().map(settled_sheen).collect(),
    });
    (capsule, FixtureTexture(separable_glow(source)))
}

// Owns no code pointer, data source, or I/O, just a sealed layer marker.
pub(crate) struct FooterBackdrop;

pub(crate) fn blur_footer_band(frame: &mut [u8], clip: Rect, dpr: f32) {
    use crate::{HEIGHT, WIDTH};
    // CSS backdrop-filter: blur(100px) in the same physical viewport.
    // The effect is low-pass only, so box-sample the already-painted scene
    // at 8 CSS px, convolve with a normalized separable Gaussian, and
    // interpolate only pixels owned by the footer. Content/glyphs after
    // this marker are composited normally, never fed back into the blur.
    let step = (8.0 * dpr).round().max(1.0) as usize;
    let dw = WIDTH.div_ceil(step);
    let dh = HEIGHT.div_ceil(step);
    let mut source = vec![[0.0_f32; 3]; dw * dh];
    for by in 0..dh {
        for bx in 0..dw {
            let (x0, y0) = (bx * step, by * step);
            let (x1, y1) = ((x0 + step).min(WIDTH), (y0 + step).min(HEIGHT));
            let mut rgb = [0_u32; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let at = (y * WIDTH + x) * 4;
                    for (sum, value) in rgb.iter_mut().zip(&frame[at..at + 3]) {
                        *sum += u32::from(*value);
                    }
                }
            }
            source[by * dw + bx] = rgb.map(|v| v as f32 / ((x1 - x0) * (y1 - y0)) as f32);
        }
    }
    let sigma = (100.0 * dpr / step as f32).clamp(1.0, 30.0);
    let radius = (3.0 * sigma).ceil() as isize;
    let mut weights: Vec<f32> = (-radius..=radius).map(|i| {
        (-0.5 * (i as f32 / sigma).powi(2)).exp()
    }).collect();
    let sum: f32 = weights.iter().sum();
    weights.iter_mut().for_each(|w| *w /= sum);
    let pass = |input: &[[f32; 3]], horizontal: bool| {
        let mut output = vec![[0.0; 3]; dw * dh];
        for y in 0..dh {
            for x in 0..dw {
                for (k, w) in weights.iter().enumerate() {
                    let off = k as isize - radius;
                    let (sx, sy) = if horizontal {
                        ((x as isize + off).clamp(0, dw as isize - 1) as usize, y)
                    } else {
                        (x, (y as isize + off).clamp(0, dh as isize - 1) as usize)
                    };
                    for (out, sample) in output[y * dw + x].iter_mut().zip(input[sy * dw + sx]) {
                        *out += sample * w;
                    }
                }
            }
        }
        output
    };
    let smooth = pass(&pass(&source, true), false);
    let lo = |v: f32| (v - 0.5).ceil().max(0.0) as usize;
    for y in lo(clip.top())..lo(clip.bottom()).min(HEIGHT) {
        let v = ((y as f32 + 0.5) / step as f32 - 0.5).clamp(0.0, (dh - 1) as f32);
        let (y0, y1) = (v.floor() as usize, (v.floor() as usize + 1).min(dh - 1));
        let fy = v.fract();
        for x in lo(clip.left())..lo(clip.right()).min(WIDTH) {
            let u = ((x as f32 + 0.5) / step as f32 - 0.5).clamp(0.0, (dw - 1) as f32);
            let (x0, x1) = (u.floor() as usize, (u.floor() as usize + 1).min(dw - 1));
            let fx = u.fract();
            let a = smooth[y0 * dw + x0];
            let b = smooth[y0 * dw + x1];
            let c = smooth[y1 * dw + x0];
            let d = smooth[y1 * dw + x1];
            let at = (y * WIDTH + x) * 4;
            for chan in 0..3 {
                let top = a[chan] * (1.0 - fx) + b[chan] * fx;
                let bottom = c[chan] * (1.0 - fx) + d[chan] * fx;
                frame[at + chan] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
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
                // SVG clips to its viewport. The captured controller contour
                // overshoots the 36px viewBox (one flattened point is at
                // x=36.2), so clamp after scanline evaluation rather than
                // letting the mesh paint outside the scaled viewport.
                let x = x.clamp(0., viewbox);
                let y = y.clamp(0., viewbox);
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
    fn counts_are_ungrouped_and_corner_badges_require_sanitized_values() {
        assert_eq!(capture_count(0), "0");
        assert_eq!(capture_count(1050), "1050");
        assert_eq!(capture_count(1_000_000), "1000000");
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
        let (focus, glow) = focus_surfaces(&art);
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
        blur_footer_band(&mut frame, footer, 1.42);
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
        let rule = recent_rule_rect(screen, 1.);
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
