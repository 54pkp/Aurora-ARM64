//! Isolated scrolled Internet peer rows: only public category and anonymous
//! peer silhouettes. Offscreen switch and row selection remain unknown.
use super::{
    ANONYMOUS_NETWORK_KEY, AnonymousField, AnonymousRowVisual, CATEGORIES, ConnectionVisual,
    Evidence, FIELD_CLASS, INTERNET_INDEX, RailTab, SecurityVisual, SignalVisual, paint,
    rail_width_for, w, within_column,
};
use crate::steam_skin::SpPalette;
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Painter, Rect, Stroke, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

const SELECTED: &str = "_1ELdDY5kb5jxjXe-FpWBo5";
const SCENE: &str = "settings.internet.scrolled1";
// Public static SteamUI snapshot sp.css @99646, @99990:
// selected children scale(1.1), 16px regular / 22px line-height,
// active background 0.22 and transparent border (not focus blue).
const CATEGORY_SCALE: f32 = 1.1;
const CATEGORY_LINE: f32 = 22.0 * CATEGORY_SCALE;
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PeerCapture {
    tab: RailTab,
    header: f32,
    row: AnonymousField,
    count: usize,
    offset: f32,
    gap: f32,
    category_baseline_css: f32,
    category_border_css: f32,
    layout_width_ratio: f32,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    RecordedScrolledPeerVisuals,
    #[cfg(test)]
    SyntheticTest,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Unknown {
    Unknown,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    InternetUnfocused,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewport {
    width: u32,
    height: u32,
    dpr: f32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema_version: u8,
    source: Source,
    scene: String,
    locale: String,
    viewport: Viewport,
    selected_category: Category,
    wifi_appearance: Unknown,
    connection: Unknown,
    selected_row: Unknown,
    complete_peer_rows: usize,
    peer_visual: AnonymousRowVisual,
    category_baseline_css: f32,
    category_border_css: f32,
}

impl PeerCapture {
    pub(crate) fn read_state(
        layout: &[u8],
        path: &Path,
        width: u32,
        height: u32,
        dpr: f32,
    ) -> Result<Self, &'static str> {
        if !path
            .file_name()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.ends_with(".internet-peer-state.json"))
        {
            return Err("expected explicit anonymous Internet peer state");
        }
        let f = File::open(path).map_err(|_| "cannot open Internet peer state")?;
        let meta = f
            .metadata()
            .map_err(|_| "cannot inspect Internet peer state")?;
        if !meta.is_file() || meta.len() > 8192 {
            return Err("expected bounded regular peer state");
        }
        let mut b = Vec::new();
        f.take(8193)
            .read_to_end(&mut b)
            .map_err(|_| "cannot read peer state")?;
        if b.len() > 8192 {
            return Err("Internet peer state too large");
        }
        Self::parse(layout, &b, width, height, dpr)
    }
    fn parse(
        layout: &[u8],
        state: &[u8],
        width: u32,
        height: u32,
        dpr: f32,
    ) -> Result<Self, &'static str> {
        let s: State =
            serde_json::from_slice(state).map_err(|_| "invalid anonymous Internet peer state")?;
        match s.source {
            Source::RecordedScrolledPeerVisuals => {}
            #[cfg(test)]
            Source::SyntheticTest => {}
        }
        let (Category::InternetUnfocused, Unknown::Unknown, Unknown::Unknown, Unknown::Unknown) = (
            s.selected_category,
            s.wifi_appearance,
            s.connection,
            s.selected_row,
        );
        let visual = s.peer_visual;
        if s.schema_version != 2
            || !s.category_baseline_css.is_finite()
            || !(0.0..=CATEGORY_LINE).contains(&s.category_baseline_css)
            || !s.category_border_css.is_finite()
            || !(0.0..=2.0).contains(&s.category_border_css)
            || s.scene != SCENE
            || !s.locale.eq_ignore_ascii_case("zh-CN")
            || s.viewport.width != width
            || s.viewport.height != height
            || !s.viewport.dpr.is_finite()
            || (s.viewport.dpr - dpr).abs() > 0.0001
            || visual.connection != ConnectionVisual::Unknown
            || visual.security_glyph != SecurityVisual::Neutral
            || visual.signal_glyph != SignalVisual::Unknown
            || !(2..=32).contains(&s.complete_peer_rows)
        {
            return Err("peer state provenance mismatch");
        }
        let ev: Evidence =
            serde_json::from_slice(layout).map_err(|_| "invalid peer structural layout")?;
        let nodes = &ev.nodes;
        if nodes.len() > 4096 {
            return Err("too many layout nodes");
        }
        let (width, height) = (width as f32, height as f32);
        let rect = |n: &super::Node| n.rect(width, height);
        let rail = nodes
            .iter()
            .find(|n| n.has("PageListColumn"))
            .and_then(rect)
            .ok_or("missing rail")?;
        let panel = nodes
            .iter()
            .find(|n| n.role == "tabpanel" && n.has("DialogContent"))
            .and_then(rect)
            .ok_or("missing panel")?;
        let tabs: Vec<_> = nodes.iter().filter(|n| n.role == "tab").collect();
        let selected: Vec<_> = tabs
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.has(SELECTED).then_some(i))
            .collect();
        if tabs.len() != CATEGORIES.len()
            || selected != [INTERNET_INDEX]
            || tabs.iter().any(|n| n.has("gpfocus"))
            || nodes
                .iter()
                .any(|n| n.role == "checkbox" || (n.role == "button" && n.has("gpfocus")))
            || (rail.right() - panel.left()).abs() > 1.0
        {
            return Err("expected selected unfocused category and offscreen switch");
        }
        let first_tab = rect(tabs[0]).ok_or("missing first tab")?;
        let header = first_tab.top() - rail.top();
        let selected_rect = rect(tabs[INTERNET_INDEX]).ok_or("missing selected tab")?;
        let tab = RailTab::parse(nodes, selected_rect, width, height)
            .ok_or("missing category silhouettes")?;
        if !(16.0..=100.0).contains(&header)
            || !within_column(rail, selected_rect)
            || (selected_rect.top() - first_tab.bottom()).abs() > 1.0
        {
            return Err("invalid category flow");
        }
        // Require fully visible peers after header; do not count clipped,
        // unclassified or unrelated fields as networks, or claim total count.
        let mut rows = Vec::new();
        for n in nodes
            .iter()
            .filter(|n| n.role == "button" && n.has(FIELD_CLASS))
        {
            let Some(r) = rect(n) else { continue };
            if r.top() < header || r.bottom() > height - 41.5 || !within_column(panel, r) {
                continue;
            }
            let mut f = AnonymousField::project(nodes, r, width, height);
            if f.label.is_none() || f.trailing_markers.is_none() || f.leading_marker.is_some() {
                continue;
            }
            f.visual = Some(visual);
            rows.push(f);
        }
        if rows.len() != s.complete_peer_rows {
            return Err("complete anonymous peer row count mismatch");
        }
        let mut row = rows[0];
        let offset = row.row.top() - header;
        // The DOM exports half-point rectangles. Average pitch across the
        // observed complete rows instead of accumulating first-gap rounding.
        let pitch = (rows.last().unwrap().row.top() - row.row.top()) / (rows.len() - 1) as f32;
        let gap = pitch - row.row.height();
        if !(0.0..=row.row.height() + 16.0).contains(&offset) || !(5.0..=7.0).contains(&gap) {
            return Err("invalid scrolled row flow");
        }
        for (i, f) in rows.iter().enumerate() {
            let r = f.row;
            if (r.height() - row.row.height()).abs() > 0.1
                || (r.width() - row.row.width()).abs() > 0.1
                || (r.left() - row.row.left()).abs() > 0.1
                || (r.top() - row.row.top() - i as f32 * (row.row.height() + gap)).abs() > 1.0
                || !match (row.flow_at(r).trailing_markers, f.trailing_markers) {
                    (Some(a), Some(b)) => a.iter().zip(b).all(|(a, b)| {
                        (a.min - b.min).length() <= 0.75 && (a.size() - b.size()).length() <= 0.1
                    }),
                    _ => false,
                }
            {
                return Err("nonuniform peer row evidence");
            }
        }
        let mut markers = row.trailing_markers.ok_or("missing peer glyph template")?;
        for (i, marker) in markers.iter_mut().enumerate() {
            let vertical = rows
                .iter()
                .map(|f| f.trailing_markers.unwrap()[i].top() - f.row.top())
                .sum::<f32>()
                / rows.len() as f32;
            *marker = marker.translate(vec2(0.0, row.row.top() + vertical - marker.top()));
        }
        row.trailing_markers = Some(markers);
        // Independently measured layout extent may differ from compositor
        // frame/DPR by a fractional CSS point. Correct peer content only.
        let layout_width_ratio = (panel.right() - rail.left()) / (crate::WIDTH as f32 / dpr);
        if !(0.995..=1.005).contains(&layout_width_ratio) {
            return Err("peer layout extent disagrees with captured viewport");
        }
        Ok(Self {
            tab,
            header,
            row,
            count: rows.len(),
            offset,
            gap,
            category_baseline_css: s.category_baseline_css,
            category_border_css: s.category_border_css,
            layout_width_ratio,
        })
    }
    pub(crate) fn paint(self, p: &Painter, screen: Rect, lang: Lang) {
        let rail = Rect::from_min_max(
            screen.min,
            pos2(
                screen.left() + rail_width_for(screen.width()),
                screen.bottom(),
            ),
        );
        let panel = Rect::from_min_max(pos2(rail.right(), screen.top()), screen.max);
        p.rect_filled(rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
        p.rect_filled(panel, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
        let tab = self.tab;
        let row = Rect::from_min_size(
            pos2(rail.left(), rail.top() + self.header + tab.row.height()),
            vec2(rail.width(), tab.row.height()),
        );
        let rp = p.with_clip_rect(row);
        // The selected, unfocused border is transparent. Its measured
        // relative CSS width is independent of a particular screenshot hash.
        let inner = Rect::from_min_max(row.min + vec2(self.category_border_css, 0.0), row.max);
        w::gradient(
            &rp,
            inner,
            SpPalette::ACTIVE_TAB_BLUE_22,
            Color32::TRANSPARENT,
            true,
        );
        let pad = (12. + 0.014 * screen.width()).min(rail.width() * 0.22);
        let (icon_center, label_left) = category_positions(row, pad, self.category_border_css);
        let icon = Rect::from_center_size(pos2(icon_center, row.center().y), tab.icon.size());
        paint_category_wireless(&rp, icon);
        paint_category_caption(&rp, row, label_left, lang, self.category_baseline_css);
        let layout_width = screen.width() * self.layout_width_ratio;
        let layout_rail = rail_width_for(layout_width);
        let layout_panel_width = layout_width - layout_rail;
        let pad = (layout_width * 0.028).min(layout_panel_width * 0.20);
        let content_w = (layout_panel_width - 2. * pad).clamp(1., 1100.);
        let x = screen.left() + layout_rail + (layout_panel_width - content_w) * 0.5;
        let body = Rect::from_min_max(
            pos2(panel.left(), panel.top() + self.header),
            pos2(panel.right(), panel.bottom() - 41.5),
        );
        let pp = p.with_clip_rect(body);
        for i in 0..self.count {
            let row = Rect::from_min_size(
                pos2(
                    x,
                    body.top() + self.offset + i as f32 * (self.row.row.height() + self.gap),
                ),
                vec2(content_w, self.row.row.height()),
            );
            let f = self.row.flow_at(row);
            pp.rect_filled(row, CornerRadius::same(2), SpPalette::GREYNEUTRAL_6);
            let (Some(label), Some([security, signal])) = (f.label, f.trailing_markers) else {
                continue;
            };
            paint::line(
                &pp,
                pos2(label.left(), label.center().y),
                Align2::LEFT_CENTER,
                tr_for_language(lang, ANONYMOUS_NETWORK_KEY),
                w::font(16.),
                SpPalette::FIELD_LABEL,
                label.width(),
            );
            paint_neutral_lock(&pp, security);
            // Uniformly muted bands mean unknown, never inferred per-row
            // strength or connection. Layout lacks band opacity observations.
            let [r, g, b, _] = SpPalette::FIELD_LABEL.to_array();
            paint_wireless_geometry(&pp, signal, Color32::from_rgba_unmultiplied(r, g, b, 64));
        }
    }
}
// Public sp.css @99187–100507: the 20px icon and 16px following
// margin are inside the flex content box scaled around 12% 50%.
// The transparent left border still consumes layout space.
fn category_positions(row: Rect, pad: f32, border: f32) -> (f32, f32) {
    let child_width = (row.width() - border - 2.0 * pad).max(0.0);
    let child_left = row.left() + border + pad - child_width * 0.12 * (CATEGORY_SCALE - 1.0);
    (
        child_left + 20.0 * CATEGORY_SCALE * 0.5,
        child_left + (20.0 + 16.0) * CATEGORY_SCALE,
    )
}

// SteamUI sp.js @14650502 selects WirelessNetwork with no strength argument
// for this public category. Definition @7334533, viewBox 0 0 36 36:
// quarter-disc radius 7.54, and three 4px bands [10.92,14.92],
// [18.46,22.46], [26,30]. This static *category* icon does not assert
// radio state or strength for any anonymous peer row.
fn paint_category_wireless(p: &Painter, rect: Rect) {
    paint_wireless_geometry(p, rect, SpPalette::HIGH_EMPHASIS);
}
fn paint_wireless_geometry(p: &Painter, rect: Rect, ink: Color32) {
    let u = rect.width().min(rect.height()) / 36.0;
    let center = rect.min + vec2(3.0, 33.0) * u;
    let point = |r: f32, i: usize| {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / 24.0;
        center + vec2(a.sin(), -a.cos()) * r * u
    };
    let mut wedge = vec![center];
    wedge.extend((0..=24).map(|i| point(7.54, i)));
    p.add(egui::Shape::convex_polygon(wedge, ink, Stroke::NONE));
    for radius in [12.92, 20.46, 28.0] {
        p.add(egui::Shape::line(
            (0..=24).map(|i| point(radius, i)).collect(),
            Stroke::new(4.0 * u, ink),
        ));
    }
}

// Observed Lock silhouette (static SteamUI sp.js @14472032/@7345154,
// 36x36 viewBox). No real security bit or action is represented.
fn paint_neutral_lock(p: &Painter, rect: Rect) {
    let u = rect.width().min(rect.height()) / 36.0;
    let xy = |x: f32, y: f32| rect.min + vec2(x, y) * u;
    let ink = SpPalette::GREYNEUTRAL_10;
    // Shackle outer radius 8, inner radius 4, vertical legs.
    let mut shackle = vec![xy(12.0, 16.0)];
    shackle.extend((0..=24).map(|i| {
        let a = std::f32::consts::PI * (1.0 - i as f32 / 24.0);
        xy(18.0 + 6.0 * a.cos(), 10.0 - 6.0 * a.sin())
    }));
    shackle.push(xy(24.0, 16.0));
    p.add(egui::Shape::line(shackle, Stroke::new(4.0 * u, ink)));
    let mut body = vec![xy(6.0, 16.0), xy(30.0, 16.0)];
    body.extend((0..=32).map(|i| {
        let a = std::f32::consts::PI * i as f32 / 32.0;
        xy(18.0 + 12.0 * a.cos(), 22.0 + 12.0 * a.sin())
    }));
    p.add(egui::Shape::convex_polygon(body, ink, Stroke::NONE));
    p.rect_filled(
        Rect::from_min_max(xy(16.0, 21.0), xy(20.0, 27.0)),
        CornerRadius::ZERO,
        SpPalette::GREYNEUTRAL_6,
    );
}

fn paint_category_caption(p: &Painter, row: Rect, left: f32, lang: Lang, baseline_css: f32) {
    let font = if lang == Lang::SimplifiedChinese {
        FontId::new(
            16.0 * CATEGORY_SCALE,
            FontFamily::Name("fixture-cjk".into()),
        )
    } else {
        w::font(16.0 * CATEGORY_SCALE)
    };
    let ink = SpPalette::HIGH_EMPHASIS;
    let mut job = LayoutJob::default();
    job.append(
        tr_for_language(lang, CATEGORIES[INTERNET_INDEX].0),
        0.0,
        TextFormat {
            font_id: font,
            color: ink,
            line_height: Some(CATEGORY_LINE),
            ..Default::default()
        },
    );
    job.wrap.max_rows = 1;
    let galley = p.layout_job(job);
    if let Some(line) = galley.rows.first()
        && let Some(glyph) = line.row.glyphs.first()
    {
        // Baseline relative to CSS line box, measured using the independent
        // CJK regular font metrics for the public category title.
        let baseline = row.center().y - CATEGORY_LINE * 0.5 + baseline_css;
        p.galley(pos2(left, baseline - line.pos.y - glyph.pos.y), galley, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn node(role: &str, tag: &str, cls: &str, rect: [f32; 4]) -> Value {
        json!({"role":role,"tag":tag,"cls":cls,"rect":rect,"text":"synthetic ignored"})
    }
    fn layout() -> Value {
        let mut n = vec![
            node("", "div", "PageListColumn", [0., 0., 270., 761.]),
            node("tabpanel", "div", "DialogContent", [270., 0., 1083., 761.]),
        ];
        for i in 0..17 {
            n.push(node(
                "tab",
                "div",
                if i == 1 { SELECTED } else { "" },
                [0., 40. + i as f32 * 42., 270., 42.],
            ));
        }
        n.push(node("", "svg", "", [30., 92., 22., 22.]));
        n.push(node(
            "",
            "div",
            super::super::TAB_LABEL_CLASS,
            [69.5, 91., 188.5, 24.],
        ));
        for i in 0..3 {
            let y = 77.5 + i as f32 * 52.5;
            n.push(node("button", "div", FIELD_CLASS, [308.5, y, 1007., 46.5]));
            n.push(node("", "svg", "", [1251.5, y + 9., 24., 24.]));
            n.push(node("", "svg", "", [1283.5, y + 9., 24., 24.]));
        }
        json!({"nodes":n})
    }
    fn state() -> Value {
        json!({"schema_version":2,"source":"synthetic_test","scene":SCENE,"locale":"zh-CN",
        "viewport":{"width":1353,"height":761,"dpr":1.42},"selected_category":"internet_unfocused",
        "wifi_appearance":"unknown","connection":"unknown","selected_row":"unknown","complete_peer_rows":3,"category_baseline_css":18.5,"category_border_css":1.40845,
        "peer_visual":{"label":"hidden","connection":"unknown","security_glyph":"neutral","signal_glyph":"unknown"}})
    }
    fn parse(l: &Value, s: &Value) -> Result<PeerCapture, &'static str> {
        PeerCapture::parse(
            &serde_json::to_vec(l).unwrap(),
            &serde_json::to_vec(s).unwrap(),
            1353,
            761,
            1.42,
        )
    }
    #[test]
    fn selected_category_scales_around_flex_origin() {
        let a = Rect::from_min_size(pos2(0.0, 0.0), vec2(270.5, 42.0));
        let b = Rect::from_min_size(pos2(10.0, 20.0), vec2(350.0, 42.0));
        let (icon_a, label_a) = category_positions(a, 30.9493, 1.40845);
        let (icon_b, label_b) = category_positions(b, 30.9493, 1.40845);
        assert!((icon_a - 40.871).abs() < 0.02);
        assert!((label_a - 69.471).abs() < 0.02);
        assert!((label_a - icon_a - 28.6).abs() < 0.001);
        assert!((label_b - icon_b - 28.6).abs() < 0.001);
        assert!(icon_b - 10.0 < icon_a); // origin tracks responsive content width
    }
    #[test]
    fn equivalent_json_binds_same_anonymous_peer() {
        let (l, s) = (layout(), state());
        let a = parse(&l, &s).unwrap();
        let b = PeerCapture::parse(
            &serde_json::to_vec_pretty(&l).unwrap(),
            &serde_json::to_vec_pretty(&s).unwrap(),
            1353,
            761,
            1.42,
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.count, 3);
    }
    #[test]
    fn peer_flow_retains_relative_rounded_geometry_and_unknown_state() {
        let cap = parse(&layout(), &state()).unwrap();
        assert!((cap.row.row.height() + cap.gap - 52.5).abs() < 0.01);
        assert!((cap.layout_width_ratio - 1353.0 / (1920.0 / 1.42)).abs() < 0.0001);
        assert_eq!(
            cap.row.visual.unwrap().connection,
            ConnectionVisual::Unknown
        );
        assert_eq!(cap.row.visual.unwrap().signal_glyph, SignalVisual::Unknown);
    }
    #[test]
    fn fabricated_state_or_focus_fails_closed() {
        let l = layout();
        for (key, v) in [
            ("selected_row", json!("selected")),
            ("wifi_appearance", json!("on")),
            ("connection", json!("connected")),
            ("complete_peer_rows", json!(4)),
            ("category_baseline_css", json!(30)),
            ("category_border_css", json!(4)),
            ("ssid", json!("fake")),
        ] {
            let mut s = state();
            s[key] = v;
            assert!(parse(&l, &s).is_err());
        }
        let mut s = state();
        s["peer_visual"]["connection"] = json!("connected");
        assert!(parse(&l, &s).is_err());
        let mut l = layout();
        l["nodes"][3]["cls"] = json!(format!("{SELECTED} gpfocus"));
        assert!(parse(&l, &state()).is_err());
    }
}
