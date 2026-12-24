//! Isolated scrolled Internet peer rows: only public category and anonymous
//! peer silhouettes. Offscreen switch and row selection remain unknown.
use super::{
    ANONYMOUS_NETWORK_KEY, AnonymousField, AnonymousRowVisual, CATEGORIES, ConnectionVisual,
    Evidence, FIELD_CLASS, INTERNET_INDEX, RailTab, SecurityVisual, SignalVisual, paint,
    rail_width_for, w, within_column,
};
use crate::steam_skin::SpPalette;
use super::settings_paint::{self, Caption, CATEGORY_LINE, CATEGORY_SCALE, PeerGlyphs, PeerSignal, RowColumn};
use egui::{Align2, FontFamily, FontId, Painter, Rect, pos2, vec2};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

const SELECTED: &str = "_1ELdDY5kb5jxjXe-FpWBo5";
const SCENE: &str = "settings.internet.scrolled1";
// Public static SteamUI snapshot sp.css @99646, @99990:
// selected children scale(1.1), 16px regular / 22px line-height,
// active background 0.22 and transparent border (not focus blue).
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
        let (rail, panel) = settings_paint::columns(screen, rail_width_for(screen.width()));
        settings_paint::paint_columns(p, rail, panel);
        let tab = self.tab;
        let row = Rect::from_min_size(
            pos2(rail.left(), rail.top() + self.header + tab.row.height()),
            vec2(rail.width(), tab.row.height()),
        );
        let rp = p.with_clip_rect(row);
        // The selected, unfocused border is transparent. Its measured
        // relative CSS width is independent of a particular screenshot hash.
        settings_paint::paint_category_highlight(&rp, row, self.category_border_css, 0.0);
        let pad = settings_paint::rail_label_inset(rail.width(), screen.width(), 1.0);
        let (icon_center, label_left) = category_positions(row, pad, self.category_border_css);
        let icon = Rect::from_center_size(pos2(icon_center, row.center().y), tab.icon.size());
        settings_paint::paint_wireless_geometry(
            &rp, icon, SpPalette::HIGH_EMPHASIS, PeerSignal::STATIC_CATEGORY,
        );
        paint_category_caption(&rp, row, label_left, lang, self.category_baseline_css);
        let layout_width = screen.width() * self.layout_width_ratio;
        let column = RowColumn::measured_peer(layout_width, rail_width_for(layout_width), screen.left());
        let body = Rect::from_min_max(
            pos2(panel.left(), panel.top() + self.header),
            pos2(panel.right(), panel.bottom() - 41.5),
        );
        let pp = p.with_clip_rect(body);
        for i in 0..self.count {
            let row = column.peer(body.top() + self.offset, i, self.row.row.height(), self.gap);
            let f = self.row.flow_at(row);
            settings_paint::paint_card(&pp, row, false, 1.0);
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
            // The measured adapter carries silhouettes, not a signal reading.
            PeerGlyphs { security: Some(security), signal, strength: PeerSignal::UNKNOWN,
                signal_ink: SpPalette::FIELD_LABEL, row_surface: SpPalette::GREYNEUTRAL_6,
            }.paint(&pp);
        }
    }
}
// Public sp.css @99187–100507: the 20px icon and 16px following
// margin are inside the flex content box scaled around 12% 50%.
// The transparent left border still consumes layout space.
fn category_positions(row: Rect, pad: f32, border: f32) -> (f32, f32) {
    settings_paint::unfocused_category_positions(row, pad, border, 1.0)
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
    Caption { font_size: 16.0 * CATEGORY_SCALE, line_height: CATEGORY_LINE,
        baseline: row.center().y - CATEGORY_LINE * 0.5 + baseline_css,
    }.paint(p, pos2(left, row.center().y), Align2::LEFT_CENTER,
        tr_for_language(lang, CATEGORIES[INTERNET_INDEX].0), font, SpPalette::HIGH_EMPHASIS);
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
        for (key, value) in [
            ("connection", json!("connected")),
            ("signal_glyph", json!("high")),
            ("signal_glyph", json!(0)),
            ("signal_glyph", json!(4)),
            ("signal_percent", json!(95)),
            ("bssid", json!("synthetic-id")),
            ("ssid", json!("synthetic-name")),
        ] {
            let mut s = state();
            s["peer_visual"][key] = value;
            assert!(parse(&l, &s).is_err());
        }
        let mut l = layout();
        l["nodes"][3]["cls"] = json!(format!("{SELECTED} gpfocus"));
        assert!(parse(&l, &state()).is_err());
    }
}
