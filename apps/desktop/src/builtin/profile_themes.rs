//! Steam's profile themes (Edit profile -> Theme): their names, swatches,
//! and preview overlay colors.
//!
//! Adapted from upstream SteamInRust PR #101 by madonchik123.
//! The colors are Steam's own, copied from the `body.<id>Theme` rules in
//! steamcommunity.com's profilev2.css.

use egui::Color32;
use i18n::t;

/// Per theme: --gradient-right, --gradient-left, --gradient-background,
/// --gradient-background-right, --gradient-background-left,
/// --color-showcase-header, --gradient-showcase-header-left,
/// --btn-background, --btn-background-hover, --btn-outline.
const CSS: &[(&str, [&str; 10])] = &[
    ("Default", ["rgba(109, 38, 44, 0.301)", "rgba(50, 255, 193, 0.103)", "rgba(34, 35, 48, 0.93)", "rgba(109, 38, 44, 0)", "rgba(50, 255, 193, 0.103)", "rgba(43, 45, 68, 0.93)", "rgba(115, 173, 184, 0.247)", "rgba(43, 52, 68)", "rgb(53, 62, 78)", "rgb(93, 102, 118)"]),
    ("Cosmic", ["rgba(248, 70, 180, 0.301)", "rgba(9, 243, 99, 0.247)", "rgba(46, 13, 36, 0.93)", "rgba(70, 227, 248, 0)", "rgba(239, 243, 9, 0.13)", "rgba(57, 24, 61, 0.93)", "rgba(20, 60, 68, 0.93)", "rgb(90, 40, 92)", "rgb(100, 50, 102)", "rgba(140, 90, 142)"]),
    ("Summer", ["rgba(252, 197, 16, 0.301)", "rgba(9, 243, 153, 0.247)", "rgba(51, 27, 16, 0.93)", "rgba(252, 197, 16, 0)", "rgba(48, 243, 9, 0.13)", "rgba(70, 53, 31, 0.93)", "rgba(33, 78, 76, 0.93)", "rgb(95, 76, 39)", "rgb(105, 86, 49)", "rgb(145, 126, 89)"]),
    ("Midnight", ["rgba(51, 54, 253, 0.233)", "rgba(12, 85, 241, 0.37)", "rgba(10, 14, 32, 0.93)", "rgba(51, 54, 253, 0)", "rgba(12, 85, 241, 0.13)", "rgba(34, 32, 61, 0.93)", "rgba(20, 33, 68, 0.93)", "rgb(38, 36, 68)", "rgb(48, 46, 78)", "rgb(88, 86, 108)"]),
    ("DarkMode", ["rgba(49, 49, 49, 0.233)", "rgba(51, 51, 51, 0.37)", "rgba(24, 24, 24, 0.93)", "rgba(34, 34, 34, 0)", "rgba(32, 32, 32, 0.13)", "rgba(0, 0, 0, 0.5)", "rgba(0, 0, 0, 0.5)", "rgba(0, 0, 0, 0.5)", "rgba(40, 40, 40, 1)", "rgb(80, 80, 80)"]),
    ("Steel", ["rgba(70, 106, 128, 0.233)", "rgba(86, 120, 134, 0.37)", "rgba(41, 46, 51, 0.93)", "rgba(17, 24, 29, 0)", "rgba(19, 27, 31, 0)", "rgba(55, 62, 76, 0.93)", "rgba(68, 83, 93, 0.93)", "rgb(66, 76, 92)", "rgb(76, 86, 102)", "rgb(106, 126, 142)"]),
    ("PinkTeal", ["rgb(139 29 68)", "rgb(137 30 67)", "rgb(0 255 255 / 15%)", "rgb(0 0 0 / 0%)", "rgb(0 0 0 / 0%)", "rgb(42 117 122)", "rgb(42 117 122)", "rgb(42 117 122)", "rgb(57 166 173)", "rgb(55 162 169)"]),
    ("MutedRed", ["rgb(142 40 40 / 23%)", "rgb(163 53 53 / 37%)", "rgb(96 17 2 / 30%)", "rgb(253 51 51 / 0%)", "rgba(241, 12, 12, 0.13)", "rgb(49 9 9 / 81%)", "rgb(182 27 23 / 35%)", "rgb(58 13 10)", "rgb(105 26 21)", "rgb(108 90 86)"]),
    ("SteamGreen", ["#393e2b", "rgb(71 78 52)", "rgb(53 58 39)", "rgb(194 253 51 / 0%)", "rgb(206 241 12 / 0%)", "rgb(62 69 44)", "rgb(83 92 60)", "rgb(73 82 53)", "rgb(82 91 59)", "rgb(92 111 45)"]),
    ("BlueRed", ["rgb(253 56 51 / 23%)", "rgb(12 230 241 / 37%)", "rgb(10 25 32 / 30%)", "rgb(253 51 51 / 15%)", "rgb(12 241 241 / 13%)", "rgb(64 23 23 / 50%)", "rgb(27 113 132 / 93%)", "rgb(45 93 111)", "rgb(36 121 130)", "rgb(86 105 108)"]),
    ("GoldBurgundy", ["rgb(253 219 51 / 23%)", "rgb(97 75 37)", "rgb(39 27 16 / 50%)", "rgb(0 0 0 / 35%)", "rgb(0 0 0 / 35%)", "rgb(53 28 22 / 76%)", "rgb(120 92 20 / 69%)", "rgb(57 38 25)", "rgb(77 52 36)", "rgb(108 90 86)"]),
    ("VibrantBlue", ["#008ada8a", "rgb(47 137 188)", "#0203048a", "rgb(253 51 51 / 0%)", "rgb(12 140 241 / 17%)", "rgb(19 57 95)", "rgb(39 106 141)", "rgb(25 70 107)", "rgb(35 87 130)", "rgb(34 88 133)"]),
    ("GoldenProfileDebut", ["rgba(156, 66, 17, 0.18)", "rgba(213, 172, 81, 0.62)", "rgba(61, 47, 20, 0.6)", "rgba(0, 0, 0, 0)", "rgba(243, 200, 9, 0.13)", "rgba(95, 72, 33, 0.82)", "rgba(155, 122, 54, 0.9)", "rgb(125, 98, 44)", "rgb(135, 108, 54)", "rgb(175, 148, 94)"]),
    ("WinterProfile2020", ["#7770A988", "#34526F88", "#34526F88", "rgba(25, 20, 65, 0.333)", "rgba(3, 7, 12, 0.333)", "#07817f", "#34526F", "#34526F", "rgb(54, 104, 151)", "#34526F"]),
    ("GoldenWeekProfile2021", ["#389bb0aa", "#2c5e83aa", "#134061aa", "#389bb066", "#2c5e8333", "#389bb0", "#2c5e83", "#2c5e83", "#1b6daa", "#2c5e83"]),
    ("Summer2021", ["#344f68", "#ee3b57b8", "#000000cc", "#c1ad4c52", "#2e6ea2a3", "#b03849a1", "#2e6986", "#309186", "#3aa89c", "#2c5e83"]),
    ("MutedBlue", ["#737d96", "rgb(115 124 147)", "#2127338c", "rgb(253 51 51 / 0%)", "rgb(20 26 49 / 13%)", "rgb(30 44 66 / 54%)", "rgb(69 79 108 / 75%)", "rgb(44 55 74)", "rgb(63 81 111)", "rgb(86 91 108)"]),
    ("Gold", ["rgb(197 164 79 / 73%)", "rgb(128 94 36)", "rgb(116 93 44 / 64%)", "rgb(0 0 0 / 35%)", "rgb(0 0 0 / 35%)", "rgb(185 145 76 / 76%)", "rgb(120 95 31 / 69%)", "rgb(145 116 66)", "rgb(169 132 68)", "rgb(108 90 86)"]),
    ("BurntOrange", ["rgb(136 66 8 / 66%)", "rgb(251 250 251 / 48%)", "rgb(47 24 6 / 65%)", "rgb(19 8 2)", "rgb(8 2 5 / 0%)", "rgb(48 12 5 / 88%)", "rgb(168 99 5 / 67%)", "rgb(50 15 7)", "rgb(89 31 17)", "rgb(86 30 17)"]),
    ("FlatGrey", ["#3b3e4100", "rgb(59 62 65 / 0%)", "rgb(59 62 65)", "rgb(59 62 65 / 0%)", "rgb(59 62 65 / 0%)", "rgb(105 110 113)", "rgb(105 110 113)", "rgb(105 110 113)", "rgb(118 122 124)", "rgb(105 110 113)"]),
    ("Purple", ["#3c2c4c", "#52298094", "#20024380", "#0f021f", "#150329", "#4c2f69", "#29113f", "#40245c", "#5f3c80", "#603689"]),
    ("GreenSlime", ["rgb(254 249 156 / 30%)", "rgb(98 145 152 / 34%)", "rgb(35 58 26 / 58%)", "rgb(0 0 0)", "rgb(0 0 0)", "rgb(27 38 18)", "rgb(113 141 46)", "rgb(33 45 20)", "rgb(80 101 35)", "rgb(86 109 37)"]),
    ("Ghost", ["rgb(82 64 83 / 52%)", "rgb(3 3 4 / 46%)", "rgb(93 123 137 / 32%)", "rgb(72 31 46)", "rgb(0 0 0)", "rgb(69 32 46)", "rgb(93 123 136)", "rgb(93 122 135)", "rgb(112 151 169)", "rgb(126 126 126 / 27%)"]),
    ("ColorNightmare", ["rgb(58 183 180 / 51%)", "rgb(243 106 9 / 25%)", "rgb(0 0 0 / 50%)", "rgb(0 0 0)", "rgb(9 243 217 / 33%)", "rgb(57 144 152 / 61%)", "rgb(198 96 50)", "rgb(45 114 123)", "rgb(196 96 50)", "rgb(196 96 50)"]),
    ("Murugiah", ["rgb(84 75 158)", "rgb(84 75 158)", "rgb(84 75 158)", "rgb(84 75 158)", "rgb(84 75 158)", "rgb(11 160 232)", "rgb(11 160 232)", "rgb(225 69 40)", "rgb(145 181 69)", "rgb(225 69 40)"]),
    ("Winter2021", ["rgb(87 136 137 / 14%)", "rgb(157 204 199 / 35%)", "rgb(22 77 81 / 88%)", "rgb(95 165 155 / 15%)", "rgb(9 243 217 / 33%)", "rgb(184 99 69)", "rgb(207 132 36)", "rgb(184 99 69)", "rgb(206 131 36)", "rgb(196 96 50)"]),
    ("Lunar2022", ["rgb(232 63 12 / 78%)", "rgb(239 65 12)", "rgb(58 44 122 / 83%)", "rgb(135 25 2 / 65%)", "rgb(211 72 31 / 60%)", "rgb(86 62 173)", "rgb(234 101 69)", "rgb(86 62 173)", "rgb(146 78 131)", "rgb(173 85 113)"]),
    ("SteamDeck", ["transparent", "transparent", "transparent", "transparent", "transparent", "rgb(149 1 169 / 19%)", "rgb(87 89 123 / 0%)", "rgb(29 10 25 / 10%)", "rgb(175 52 149 / 21%)", "rgb(29 10 25 / 0%)"]),
    ("Steam3000", ["rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)", "rgb(231 196 52)", "rgb(239 0 255)", "rgba(0, 0, 0, 0)", "rgb(46, 46, 46)", "rgba(0, 0, 0, 0)"]),
];

/// One theme's colors, as Steam uses them on a profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SteamTheme {
    pub right: Color32,
    pub left: Color32,
    pub background: Color32,
    pub background_right: Color32,
    pub background_left: Color32,
    pub swatch: Color32,
    /// --color-showcase-header and --gradient-showcase-header-left.
    pub showcase_header: Color32,
    pub showcase_header_left: Color32,
    /// --btn-background.
    pub button: Color32,
    /// A game profile's theme: its content area is a blur of the background,
    /// so panels add only their own (often see-through) color on top.
    pub frosted: bool,
}

/// Steam's CSS variable names, in the `CSS` table's order.
const VARS: [&str; 10] = [
    "--gradient-right",
    "--gradient-left",
    "--gradient-background",
    "--gradient-background-right",
    "--gradient-background-left",
    "--color-showcase-header",
    "--gradient-showcase-header-left",
    "--btn-background",
    "--btn-background-hover",
    "--btn-outline",
];

/// A game profile's own colors (its `body.GameProfileTheme` rule), with
/// Steam's default for any variable it leaves out.
pub(crate) fn from_vars(vars: &[(String, String)]) -> Option<SteamTheme> {
    let default = CSS.iter().find(|(n, _)| *n == "Default")?.1;
    let colors = VARS.map(|key| {
        vars.iter().find(|(k, _)| k == key).and_then(|(_, value)| checked_css_color(value))
    });
    // A payload with no recognized, usable theme color is not a theme.
    // Do not show Default/frosting as if it were this game profile's preview.
    if colors.iter().all(Option::is_none) {
        return None;
    }
    Some(SteamTheme {
        frosted: true,
        ..build(|i| colors[i].unwrap_or_else(|| css_color(default[i])), Color32::BLACK)
    })
}

fn build(c: impl Fn(usize) -> Color32, swatch: Color32) -> SteamTheme {
    SteamTheme {
        right: c(0),
        left: c(1),
        background: c(2),
        background_right: c(3),
        background_left: c(4),
        swatch,
        showcase_header: c(5),
        showcase_header_left: c(6),
        button: c(7),
        frosted: false,
    }
}

const SWATCH: &[(&str, &str)] = &[
    ("Default", "#2b3436"),
    ("Cosmic", "#5e2e6d"),
    ("Summer", "#815f1f"),
    ("DarkMode", "#161616"),
    ("Steel", "#424852"),
];

fn parse_hex(s: &str) -> Option<Color32> {
    let hex = s.trim().strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    match hex.len() {
        6 => Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// A CSS color as Steam writes them: `#hex`, `rgb()`/`rgba()` with commas
/// or spaces and an optional `/ 50%` alpha, or `transparent`.
fn css_color(s: &str) -> Color32 {
    checked_css_color(s).unwrap_or(Color32::TRANSPARENT)
}

fn checked_css_color(s: &str) -> Option<Color32> {
    let s = s.trim();
    if s == "transparent" {
        return Some(Color32::TRANSPARENT);
    }
    if s.starts_with('#') {
        return parse_hex(s);
    }
    let (func, args) = s.split_once('(')?;
    if !matches!(func, "rgb" | "rgba") {
        return None;
    }
    let parts = args.strip_suffix(')')?
        .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
        .filter(|p| !p.is_empty()).collect::<Vec<_>>();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let channel = |i: usize| {
        let value = parts[i].parse::<f32>().ok()?;
        (0.0..=255.0).contains(&value).then_some(value as u8)
    };
    let alpha = match parts.get(3) {
        Some(a) if a.ends_with('%') => a.strip_suffix('%')?.parse::<f32>().ok()? / 100.0,
        Some(a) => a.parse::<f32>().ok()?,
        None => 1.0,
    };
    if !(0.0..=1.0).contains(&alpha) {
        return None;
    }
    Some(Color32::from_rgba_unmultiplied(channel(0)?, channel(1)?, channel(2)?, (alpha * 255.0).round() as u8))
}

#[derive(Clone, Copy)]
struct Glow {
    center: egui::Pos2,
    radius: f32,
    start: f32,
    from: Color32,
    to: Color32,
}

impl Glow {
    fn at(&self, p: egui::Pos2) -> Color32 {
        let t = (p.distance(self.center) / self.radius.max(1.0)).clamp(0.0, 1.0);
        let f = ((t - self.start) / (1.0 - self.start).max(0.001)).clamp(0.0, 1.0);
        let [r0, g0, b0, a0] = self.from.to_srgba_unmultiplied();
        let [r1, g1, b1, a1] = self.to.to_srgba_unmultiplied();
        // Premultiplied Color32 stores alpha == 0 as RGB (0, 0, 0); keep the source hue
        // when fading to transparent instead of darkening through black.
        let (r1, g1, b1) = if a1 == 0 { (r0, g0, b0) } else { (r1, g1, b1) };
        let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
        Color32::from_rgba_unmultiplied(lerp(r0, r1), lerp(g0, g1), lerp(b0, b1), (a0 as f32 * (1.0 - f)).round() as u8)
    }
}

fn blend(below: Color32, top: Color32) -> Color32 {
    let k = 1.0 - top.a() as f32 / 255.0;
    let c = |x: u8, y: u8| (x as f32 + y as f32 * k).round().min(255.0) as u8;
    Color32::from_rgba_premultiplied(c(top.r(), below.r()), c(top.g(), below.g()), c(top.b(), below.b()), c(top.a(), below.a()))
}

fn shade(base: Color32, glows: &[Glow], p: egui::Pos2) -> Color32 {
    glows.iter().fold(base, |c, g| blend(c, g.at(p)))
}

fn rect_mesh(rect: egui::Rect, base: Color32, glows: &[Glow]) -> egui::Mesh {
    let n = 20u32;
    let mut mesh = egui::Mesh::default();
    for j in 0..=n {
        for i in 0..=n {
            let p = rect.min + egui::vec2(rect.width() * i as f32 / n as f32, rect.height() * j as f32 / n as f32);
            mesh.colored_vertex(p, shade(base, glows, p));
        }
    }
    for j in 0..n {
        for i in 0..n {
            let k = j * (n + 1) + i;
            mesh.add_triangle(k, k + 1, k + n + 2);
            mesh.add_triangle(k, k + n + 2, k + n + 1);
        }
    }
    mesh
}

fn circle_mesh(center: egui::Pos2, radius: f32, base: Color32, glows: &[Glow]) -> egui::Mesh {
    let (rings, segs) = (10u32, 48u32);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, shade(base, glows, center));
    for r in 1..=rings {
        let rad = radius * r as f32 / rings as f32;
        for s in 0..segs {
            let a = std::f32::consts::TAU * s as f32 / segs as f32;
            let p = center + egui::vec2(a.cos(), a.sin()) * rad;
            mesh.colored_vertex(p, shade(base, glows, p));
        }
    }
    for s in 0..segs {
        mesh.add_triangle(0, 1 + s, 1 + (s + 1) % segs);
    }
    for r in 1..rings {
        let (inner, outer) = (1 + (r - 1) * segs, 1 + r * segs);
        for s in 0..segs {
            let n = (s + 1) % segs;
            mesh.add_triangle(inner + s, outer + s, outer + n);
            mesh.add_triangle(inner + s, outer + n, inner + n);
        }
    }
    mesh
}

impl SteamTheme {
    /// A panel's fill. Game profiles often make `--gradient-background` fully
    /// see-through, but Steam's panels still darken the background behind
    /// them, so the theme color is laid over a translucent black.
    pub(crate) fn panel_fill(&self) -> Color32 {
        const MIN_ALPHA: u8 = 150;
        // Over a game profile's blur only the theme's own color, no black box.
        if self.frosted || self.background.a() >= MIN_ALPHA {
            return self.background;
        }
        blend(Color32::from_black_alpha(MIN_ALPHA), self.background)
    }

    /// The page column behind header and panels (Steam paints the theme's
    /// background there, a shade lighter than the panels sit on).
    pub(crate) fn column_fill(&self) -> Color32 {
        blend(Color32::from_black_alpha(90), self.background.gamma_multiply(0.55))
    }

    /// The tint over a game profile's frosted (blurred) content area.
    pub(crate) fn frost_tint(&self) -> Color32 {
        blend(Color32::from_black_alpha(60), self.background)
    }

    fn picker_glows(&self, box_: egui::Rect, size: f32) -> ([Glow; 2], Color32) {
        let kx = box_.width() / size;
        // On compact / short preview rects, scale vertical placement into the available height
        // so both glow centers stay inside the box instead of clipping off the bottom edge.
        let ky = kx.min(box_.height() / 200.0);
        let k_rad = (kx * ky).sqrt();
        let at = |x: f32, y: f32| box_.min + egui::vec2(x * kx, y * ky);
        let left = Glow { center: at(11.0, 126.0), radius: 187.0 * k_rad, start: 0.0, from: self.left, to: self.background_left };
        let right = Glow { center: at(385.0, 148.0), radius: 320.0 * k_rad, start: 0.349, from: self.right, to: self.background_right };
        ([left, right], self.background.gamma_multiply(0.23))
    }

    fn swatch_glows(&self, box_: egui::Rect) -> ([Glow; 2], Color32) {
        let (mut glows, tint) = self.picker_glows(box_, 382.0);
        // Fully transparent overlay themes (e.g. SteamDeck, Steam3000) carry their visual identity
        // in showcase/button accents; use them as fallback swatch glows instead of solid black.
        if self.left.a() == 0 && self.right.a() == 0 && self.background.a() == 0 {
            let left = if self.showcase_header_left.a() > 0 { self.showcase_header_left } else { self.button };
            let right = if self.showcase_header.a() > 0 { self.showcase_header } else { left };
            glows[0].from = left;
            glows[0].to = Color32::TRANSPARENT;
            glows[1].from = right;
            glows[1].to = Color32::TRANSPARENT;
        }
        (glows, tint)
    }

    pub(crate) fn swatch_shape(&self, center: egui::Pos2, radius: f32) -> egui::Shape {
        if !center.x.is_finite() || !center.y.is_finite() || !radius.is_finite() || radius <= 0.0 {
            return egui::Shape::Noop;
        }
        let box_ = egui::Rect::from_center_size(center, egui::Vec2::splat(radius * 2.0));
        let (glows, tint) = self.swatch_glows(box_);
        let base = blend(self.swatch, tint);
        egui::Shape::mesh(circle_mesh(center, radius, base, &glows))
    }

    pub(crate) fn preview_overlay(&self, rect: egui::Rect) -> egui::Shape {
        if !rect.min.x.is_finite()
            || !rect.min.y.is_finite()
            || !rect.max.x.is_finite()
            || !rect.max.y.is_finite()
            || rect.width() <= 0.0
            || rect.height() <= 0.0
        {
            return egui::Shape::Noop;
        }
        let (glows, tint) = self.picker_glows(rect, 401.0);
        egui::Shape::mesh(rect_mesh(rect, tint, &glows))
    }
}

pub(crate) fn get(id: &str) -> Option<SteamTheme> {
    let id = if id.is_empty() { "Default" } else { id.strip_suffix("Theme").unwrap_or(id) };
    let (_, v) = CSS.iter().find(|(name, _)| name.eq_ignore_ascii_case(id))?;
    let swatch = SWATCH.iter().find(|(n, _)| n.eq_ignore_ascii_case(id)).map(|(_, h)| css_color(h)).unwrap_or(Color32::BLACK);
    Some(build(|i| css_color(v[i]), swatch))
}

pub(crate) fn name(id: &str, title: &str) -> String {
    let known = match id {
        "" | "Default" => Some(t!("Default Theme")),
        "Summer" => Some(t!("Summer")),
        "Midnight" => Some(t!("Midnight")),
        "Steel" => Some(t!("Steel")),
        "Cosmic" => Some(t!("Cosmic")),
        "DarkMode" => Some(t!("Dark Mode")),
        _ => None,
    };
    if let Some(n) = known {
        return n.to_string();
    }
    let title = title.trim();
    if !title.is_empty() && !title.starts_with('#') {
        return title.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut out = String::new();
    for (i, ch) in id.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_steams_colors() {
        use egui::Color32;
        assert_eq!(super::css_color("rgb(95, 76, 39)"), Color32::from_rgb(95, 76, 39));
        assert_eq!(super::css_color("rgba(0, 0, 0, 0.5)").a(), 128);
        assert_eq!(super::css_color("rgb(0 255 255 / 15%)").to_srgba_unmultiplied(), [0, 255, 255, 38]);
        assert_eq!(super::css_color("#393e2b"), Color32::from_rgb(0x39, 0x3e, 0x2b));
        assert!(super::get("Summer").is_some() && super::get("DarkModeTheme").is_some() && super::get("").is_some());
        assert!(super::get("NoSuchTheme").is_none());
        assert_eq!(super::name("GoldBurgundy", "#ProfileTheme_GoldBurgundy"), "Gold Burgundy");
        // A game profile's own colors, with Steam's default for the rest.
        let game = super::from_vars(&[("--color-showcase-header".into(), "rgb(120, 20, 40)".into()), ("--gradient-background".into(), "rgba(255, 255, 255, 0)".into())]).unwrap();
        assert_eq!(game.showcase_header, Color32::from_rgb(120, 20, 40));
        assert_eq!(game.background.a(), 0);
        // …and sits on the blurred background, so its panels add no black box;
        // other themes' panels never turn fully see-through.
        assert!(game.frosted && game.panel_fill().a() == 0);
        let clear = super::SteamTheme { background: Color32::TRANSPARENT, ..super::get("Summer").unwrap() };
        assert!(clear.panel_fill().a() >= 150);
        assert_eq!(game.button, Color32::from_rgb(43, 52, 68));
        assert!(super::from_vars(&[]).is_none());
    }

    #[test]
    fn w52_theme_preview_does_not_substitute_old_or_fabricated_colors() {
        use egui::Color32;
        let summer = super::get("SummerTheme").unwrap();
        assert_ne!(super::get("Midnight").unwrap(), summer);
        assert!(super::get("SummerThemeTheme").is_none());
        assert!(super::get(" ").is_none());
        assert_eq!(super::get("DefaultTheme"), super::get(""));
        let field = "--gradient-background".to_owned();
        for malformed in ["not-a-color", "rgb(7, bad, 9)", "rgb(256 80 0)", "rgba(4, 5, 6, NaN)", "#zz8822"] {
            assert!(super::from_vars(&[(field.clone(), malformed.into())]).is_none());
        }
        assert!(super::from_vars(&[("--unknown-theme-variable".into(), "rgb(7, 8, 9)".into())]).is_none());
        let clear = super::from_vars(&[(field, "transparent".into())]).unwrap();
        assert_eq!(clear.background, Color32::TRANSPARENT, "valid transparent is not missing");
        assert_eq!(super::get("SummerTheme"), Some(summer), "switching through unknown states does not affect known choices");
    }

    #[test]
    fn compact_theme_previews_keep_transparent_overlays_and_distinct_swatches() {
        use egui::{Color32, Pos2, Rect, vec2};
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(401.0, 64.0));
        let mut accents = Vec::new();
        for id in ["SteamDeck", "Steam3000"] {
            let theme = super::get(id).unwrap();
            let (overlay, tint) = theme.picker_glows(rect, 401.0);
            assert_eq!(tint.a(), 0);
            for glow in overlay {
                assert_eq!(glow.from.a(), 0);
                assert!(rect.contains(glow.center));
            }
            let (swatch, _) = theme.swatch_glows(rect);
            assert_ne!(swatch[1].from, Color32::TRANSPARENT);
            accents.push(swatch[1].from);
        }
        assert_ne!(accents[0], accents[1]);
        assert_eq!(super::name("GoldBurgundy", "  #ProfileTheme_GoldBurgundy  "), "Gold Burgundy");
        assert_eq!(super::name("Custom", " 暖色\n主题  "), "暖色 主题");
    }

    #[test]
    fn transparent_glow_endpoint_preserves_hue_instead_of_darkening_to_black() {
        use egui::{Color32, Pos2};

        let glow = super::Glow {
            center: Pos2::ZERO,
            radius: 100.0,
            start: 0.0,
            from: Color32::from_rgba_unmultiplied(252, 197, 16, 200),
            to: Color32::from_rgba_unmultiplied(252, 197, 16, 0),
        };
        let mid = glow.at(Pos2::new(50.0, 0.0)).to_srgba_unmultiplied();
        assert_eq!(mid[3], 100);
        assert!(mid[0] >= 245 && mid[1] >= 190 && mid[2] <= 24, "unexpected dark shift: {mid:?}");

        // Non-transparent endpoints still interpolate RGB hue normally.
        let hue_shift = super::Glow {
            to: Color32::from_rgba_unmultiplied(10, 20, 240, 100),
            ..glow
        };
        let shifted = hue_shift.at(Pos2::new(50.0, 0.0)).to_srgba_unmultiplied();
        assert!(shifted[2] > 100 && shifted[0] < 150, "expected hue shift: {shifted:?}");
    }
}
