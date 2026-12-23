//! Paint a read-only projection of authorized Settings DOM geometry.
//! No capture text, assets, or network/account state are deserialized.
//! Switch appearance is measured geometry, never a live or inferred radio value.

use super::{paint, w};
use crate::steam_skin::SpPalette;
use egui::{Align2, Color32, CornerRadius, Painter, Rect, pos2, vec2};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;

#[allow(dead_code)]
#[path = "../../../crates/ui/src/icons.rs"]
mod icons;

// "settings.internet.default" PageListColumn order. Catalog and icons are
// installed product assets; neither arbitrary DOM text nor CSS is rendered.
const CATEGORIES: [(&str, &str); 17] = [
    ("System", icons::GEAR),
    ("Internet", icons::GLOBE),
    ("Storage", icons::DRIVES),
    ("Bluetooth", icons::LINK),
    ("Display", icons::MONITOR),
    ("Power", icons::LIGHTNING),
    ("Audio", icons::SPEAKER_HIGH),
    ("Controller", icons::CONTROLLER),
    ("Keyboard", icons::KEYBOARD),
    ("Customization", icons::PALETTE),
    ("Accessibility", icons::USER_CIRCLE),
    ("Security|gap19-title", icons::LOCK),
    ("Notifications", icons::BELL),
    ("Friends & Chat", icons::USERS),
    ("Downloads", icons::DOWNLOAD),
    ("Cloud|settings_rail", icons::CLOUD_CHECK),
    ("In Game", icons::STACK),
];
const INTERNET_INDEX: usize = 1;
const WIFI_UNVERIFIED_KEY: &str = "State unverified|capture-settings";
const ANONYMOUS_NETWORK_KEY: &str = "Network (name hidden)|capture-settings";
// Compact Toggle classes from the same pinned Internet layout. Only roles and
// rectangles are accepted; no checked bit, network identity, or CSS is loaded.
const TOGGLE_TRACK_CLASS: &str = "_2bl0iQ9xigbq4Zd1NI6NZl";
const TOGGLE_THUMB_CLASS: &str = "_1PQppcgkuXQAiFPar9AGi-";
const WIFI_KEY: &str = "Enable Wi-Fi|capture-settings";
const SECTION_KEYS: [&str; 2] = [
    "Connected network|capture-settings",
    "Networks found|capture-settings",
];
// Steam's pinned DOM class for the elevated Field container. Restrict it to
// the Internet tabpanel, two known section boundaries, and button-role rows.
const FIELD_CLASS: &str = "eKmEXJCm_lgme24Fp_HWt";

pub(crate) fn label_keys() -> impl Iterator<Item = &'static str> {
    CATEGORIES
        .into_iter()
        .map(|(key, _)| key)
        .chain([WIFI_KEY, WIFI_UNVERIFIED_KEY, ANONYMOUS_NETWORK_KEY])
        .chain(SECTION_KEYS)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettingsCapture {
    rail: Rect,
    tabs: Vec<Rect>,
    panel: Rect,
    title: Rect,
    wifi_field: Rect,
    wifi_switch: SwitchAppearance,
    sections: [Rect; 2],
    network_fields: Vec<Rect>,
}

/// A frozen paint-only checkbox silhouette. Deliberately no bool or command.
#[derive(Clone, Debug, PartialEq)]
struct SwitchAppearance {
    track: Rect,
    thumb: Rect,
}

impl SwitchAppearance {
    fn parse(nodes: &[Node], field: Rect, width: f32, height: f32) -> Option<Self> {
        let checkbox = unique_box(nodes, field, width, height, |n| n.role == "checkbox")?;
        let track = unique_box(nodes, checkbox, width, height, |n| {
            n.has(TOGGLE_TRACK_CLASS)
        })?;
        let thumb = unique_box(nodes, track, width, height, |n| n.has(TOGGLE_THUMB_CLASS))?;
        // The captured bounds establish appearance, not semantic checked/on/off.
        // Reject unrelated controls or an implausible, displaced silhouette.
        if (track.width() - checkbox.width()).abs() > 0.1
            || (track.height() - checkbox.height()).abs() > 0.1
            || track.width() <= track.height()
            || (thumb.width() - track.height()).abs() > 0.1
            || (thumb.height() - track.height()).abs() > 0.1
        {
            return None;
        }
        Some(Self { track, thumb })
    }

    fn paint(&self, p: &Painter) {
        let radius = (self.track.height() * 0.5).round().clamp(0.0, 255.0) as u8;
        p.rect_filled(
            self.track,
            CornerRadius::same(radius),
            SpPalette::SURFACE_TRANSLUCENT_15,
        );
        p.circle_filled(
            self.thumb.center(),
            self.thumb.width() * 0.5,
            SpPalette::HIGH_EMPHASIS,
        );
    }
}

#[derive(Deserialize)]
struct Evidence {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    #[serde(default)]
    role: String,
    #[serde(default)]
    cls: String,
    rect: [f32; 4],
}

impl Node {
    fn has(&self, class: &str) -> bool {
        self.cls.split_ascii_whitespace().any(|word| word == class)
    }

    fn rect(&self, width: f32, height: f32) -> Option<Rect> {
        let [x, y, w, h] = self.rect;
        (self.rect.into_iter().all(f32::is_finite)
            && x >= 0.0
            && y >= 0.0
            && w > 0.0
            && h > 0.0
            && x + w <= width + 1.0
            && y + h <= height * 2.0)
            .then(|| Rect::from_min_size(pos2(x, y), vec2(w, h)))
    }
}

impl SettingsCapture {
    /// Parse geometry only, fail closed if the pinned Internet-layout structure
    /// changed. Whole row rectangles are retained, even if partially clipped.
    pub(crate) fn parse(bytes: &[u8], width: f32, height: f32) -> Option<Self> {
        let evidence: Evidence = serde_json::from_slice(bytes).ok()?;
        let nodes = &evidence.nodes;
        if nodes.len() > 4096 {
            return None;
        }
        let get = |node: &Node| node.rect(width, height);
        let rail = get(nodes.iter().find(|n| n.has("PageListColumn"))?)?;
        let panel = get(nodes
            .iter()
            .find(|n| n.role == "tabpanel" && n.has("DialogContent"))?)?;
        if rail.left() != 0.0 || (rail.right() - panel.left()).abs() > 1.0 {
            return None;
        }

        let mut tabs = Vec::with_capacity(CATEGORIES.len());
        let mut selected = None;
        for node in nodes.iter().filter(|n| n.role == "tab") {
            let rect = get(node)?;
            if !within_column(rail, rect) {
                return None;
            }
            if node.has("gpfocus") && selected.replace(tabs.len()).is_some() {
                return None;
            }
            tabs.push(rect);
        }
        if tabs.len() != CATEGORIES.len() || selected != Some(INTERNET_INDEX) || !in_order(&tabs) {
            return None;
        }

        let title = get(nodes
            .iter()
            .find(|n| n.role == "heading" && n.has("DialogHeader"))?)?;
        let headings = nodes
            .iter()
            .filter(|n| n.role == "heading" && n.has("SettingsDialogSubHeader"))
            .map(get)
            .collect::<Option<Vec<_>>>()?;
        let sections: [Rect; 2] = headings.try_into().ok()?;
        let wifi_field = get(nodes
            .iter()
            .find(|n| n.has(FIELD_CLASS) && n.role.is_empty())?)?;
        if ![title, wifi_field, sections[0], sections[1]]
            .into_iter()
            .all(|r| within_column(panel, r))
            || !in_order(&[title, wifi_field, sections[0], sections[1]])
        {
            return None;
        }
        let wifi_switch = SwitchAppearance::parse(nodes, wifi_field, width, height)?;
        let network_fields = nodes
            .iter()
            .filter(|n| n.role == "button" && n.has(FIELD_CLASS))
            .map(get)
            .collect::<Option<Vec<_>>>()?;
        if network_fields.len() > 32
            || !in_order(&network_fields)
            || !network_fields.iter().all(|r| {
                within_column(panel, *r)
                    && r.top() >= sections[0].bottom()
                    && (r.bottom() <= sections[1].top() + 0.01
                        || r.top() >= sections[1].bottom() - 0.01)
            })
            || !network_fields
                .iter()
                .any(|r| r.bottom() <= sections[1].top())
            || !network_fields
                .iter()
                .any(|r| r.top() >= sections[1].bottom())
        {
            return None;
        }

        Some(Self {
            rail,
            tabs,
            panel,
            title,
            wifi_field,
            wifi_switch,
            sections,
            network_fields,
        })
    }

    pub(crate) fn paint(&self, p: &Painter, body: Rect, lang: Lang) {
        let body_painter = p.with_clip_rect(body);
        let rail_painter = body_painter.with_clip_rect(self.rail.intersect(body));
        let panel_painter = body_painter.with_clip_rect(self.panel.intersect(body));
        body_painter.rect_filled(
            Rect::from_min_max(body.min, pos2(self.rail.right(), body.bottom())),
            CornerRadius::ZERO,
            SpPalette::PROPERTIES_NAV_BG,
        );
        // The compositor can represent fractional measured screen edges that
        // layout nodes round to half a CSS pixel; fill those edges too.
        body_painter.rect_filled(
            Rect::from_min_max(pos2(self.panel.left(), body.top()), body.max),
            CornerRadius::ZERO,
            SpPalette::PROPERTIES_CONTENT_BG,
        );

        // Group gaps come from the measured rail; use the existing production
        // separator token only where there is evidence for a real group break.
        let rail_inset = (12.0 + 0.014 * body.width()).min(self.rail.width() * 0.22);
        for pair in self.tabs.windows(2) {
            let gap = pair[1].top() - pair[0].bottom();
            if gap >= 8.0 {
                let y = pair[0].bottom() + gap * 0.5;
                rail_painter.rect_filled(
                    Rect::from_min_max(
                        pos2(self.rail.left() + rail_inset, y - 0.5),
                        pos2(self.rail.right() - rail_inset, y + 0.5),
                    ),
                    CornerRadius::ZERO,
                    SpPalette::FIELD_SEPARATOR,
                );
            }
        }

        for (index, (&tab, &(key, icon))) in self.tabs.iter().zip(&CATEGORIES).enumerate() {
            if !tab.intersects(body) {
                continue;
            }
            let active = index == INTERNET_INDEX;
            let ink = if active {
                w::gradient(
                    &rail_painter,
                    tab,
                    SpPalette::ACTIVE_TAB_BLUE_40,
                    Color32::TRANSPARENT,
                    true,
                );
                rail_painter.rect_filled(
                    Rect::from_min_size(tab.min, vec2(1.0, tab.height())),
                    CornerRadius::ZERO,
                    SpPalette::BLUE_8,
                );
                SpPalette::HIGH_EMPHASIS
            } else {
                SpPalette::GREYNEUTRAL_12
            };
            // Steam PageListItem focus growth uses the 12% CSS origin; the
            // measured tab bounds and DPR transform do not change.
            let zoom = if active { 1.1 } else { 1.0 };
            let origin = tab.width() * 0.12;
            let x_for = |offset: f32| tab.left() + origin + (offset - origin) * zoom;
            rail_painter.text(
                pos2(x_for(rail_inset) + 11.5, tab.center().y),
                Align2::CENTER_CENTER,
                icon,
                w::font(if active { 22.0 } else { 20.0 }),
                ink,
            );
            let x = x_for(rail_inset + 36.0);
            paint::line(
                &rail_painter,
                pos2(x, tab.center().y),
                Align2::LEFT_CENTER,
                tr_for_language(lang, key),
                w::font(if active { 17.6 } else { 16.0 }),
                ink,
                tab.right() - x - 12.0,
            );
        }

        let ink = Color32::from_rgb(220, 222, 223); // Settings Field foreground.
        let draw = |at: Rect, key, font, color| {
            paint::line(
                &panel_painter,
                pos2(at.left(), at.center().y),
                Align2::LEFT_CENTER,
                tr_for_language(lang, key),
                font,
                color,
                at.width(),
            );
        };
        draw(
            self.title,
            CATEGORIES[INTERNET_INDEX].0,
            w::font_bold(22.0),
            SpPalette::HIGH_EMPHASIS,
        );

        for &row in self
            .network_fields
            .iter()
            .chain(std::iter::once(&self.wifi_field))
        {
            if row.intersects(body) {
                panel_painter.rect_filled(row, CornerRadius::same(2), SpPalette::GREYNEUTRAL_6);
            }
        }
        draw(
            Rect::from_min_max(
                self.wifi_field.min + vec2(12.0, 0.0),
                self.wifi_field.max - vec2(12.0, 0.0),
            ),
            WIFI_KEY,
            w::font(16.0),
            ink,
        );
        // Present the measured switch shape, but do not imply that its snapshot
        // position establishes a live radio state. Its state label is explicit.
        self.wifi_switch.paint(&panel_painter);
        let switch_left = self.wifi_switch.track.left() - 12.0;
        let status_width = switch_left - self.wifi_field.center().x;
        if status_width > 0.0 {
            paint::line(
                &panel_painter,
                pos2(switch_left, self.wifi_field.center().y),
                Align2::RIGHT_CENTER,
                tr_for_language(lang, WIFI_UNVERIFIED_KEY),
                w::font(16.0),
                SpPalette::GREYNEUTRAL_12,
                status_width,
            );
        }

        for &row in &self.network_fields {
            if row.intersects(body) && row.width() > 24.0 {
                draw(
                    Rect::from_min_max(row.min + vec2(12.0, 0.0), row.max - vec2(12.0, 0.0)),
                    ANONYMOUS_NETWORK_KEY,
                    w::font(16.0),
                    ink,
                );
            }
        }
        for (&rect, key) in self.sections.iter().zip(SECTION_KEYS) {
            draw(rect, key, w::font_medium(16.0), ink);
        }
        // SSIDs and signal/security/connection fields remain absent. The
        // repeated labels are deliberate redaction text, not invented names.
    }
}

fn contains_box(outer: Rect, inner: Rect) -> bool {
    inner.left() >= outer.left() - 0.01
        && inner.right() <= outer.right() + 0.01
        && inner.top() >= outer.top() - 0.01
        && inner.bottom() <= outer.bottom() + 0.01
}

fn unique_box(
    nodes: &[Node],
    outer: Rect,
    width: f32,
    height: f32,
    matches: impl Fn(&Node) -> bool,
) -> Option<Rect> {
    let mut found = nodes.iter().filter(|node| matches(node));
    let rect = found.next()?.rect(width, height)?;
    if found.next().is_some() || !contains_box(outer, rect) {
        return None;
    }
    Some(rect)
}

fn within_column(column: Rect, rect: Rect) -> bool {
    rect.left() >= column.left() - 1.0 && rect.right() <= column.right() + 1.0
}

fn in_order(rects: &[Rect]) -> bool {
    rects.windows(2).all(|r| r[0].bottom() <= r[1].top() + 0.01)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn node(role: &str, class: &str, rect: [f32; 4]) -> Value {
        json!({"role": role, "cls": class, "rect": rect})
    }

    fn evidence() -> Vec<Value> {
        let mut nodes = vec![
            node("", "PageListColumn", [0.0, 0.0, 250.0, 864.0]),
            node("tabpanel", "DialogContent", [250.0, 0.0, 1286.0, 864.0]),
            node("heading", "DialogHeader", [290.0, 64.0, 1200.0, 28.0]),
            node("", FIELD_CLASS, [290.0, 102.0, 1200.0, 46.0]),
            node(
                "heading",
                "SettingsDialogSubHeader",
                [290.0, 172.0, 1200.0, 36.0],
            ),
            node(
                "heading",
                "SettingsDialogSubHeader",
                [290.0, 278.5, 1200.0, 36.0],
            ),
            node("button", FIELD_CLASS, [290.0, 208.0, 1200.0, 46.5]),
            node("button", FIELD_CLASS, [290.0, 314.5, 1200.0, 46.5]),
        ];
        for index in 0..CATEGORIES.len() {
            let class = if index == INTERNET_INDEX {
                "gpfocus"
            } else {
                ""
            };
            nodes.push(node(
                "tab",
                class,
                [0.0, 40.0 + index as f32 * 42.0, 250.0, 42.0],
            ));
        }
        nodes.extend([
            node("checkbox", "", [1430.0, 114.0, 38.0, 22.0]),
            node("", TOGGLE_TRACK_CLASS, [1430.0, 114.0, 38.0, 22.0]),
            node("", TOGGLE_THUMB_CLASS, [1446.0, 114.0, 22.0, 22.0]),
        ]);
        nodes
    }

    fn project(nodes: Vec<Value>) -> Option<SettingsCapture> {
        let bytes = serde_json::to_vec(&json!({"nodes": nodes})).unwrap();
        SettingsCapture::parse(&bytes, 1536.0, 864.0)
    }

    #[test]
    fn projection_keeps_css_geometry_and_discards_even_non_text_private_fields() {
        let nodes = evidence();
        let baseline = project(nodes.clone()).unwrap();
        let mut nodes = nodes;
        nodes[6]["text"] = json!({"SSID": ["never", "displayed"]});
        nodes[6]["style"] = json!({"backgroundImage": "url(never-read.png)"});
        let projected = project(nodes).unwrap();
        assert_eq!(projected, baseline);
        assert_eq!(projected.rail.width(), 250.0);
        assert_eq!(projected.network_fields.len(), 2);
        assert_eq!(projected.network_fields[1].top(), 314.5);
        // Same CSS projection on the alternative 1.25 DPR viewport: convert
        // once in the compositor, not in the Settings specific layout.
        assert_eq!(projected.rail.width() * 1.25, 312.5);
    }

    #[test]
    fn wrong_focus_or_unproven_row_structure_is_not_rendered() {
        let mut wrong_focus = evidence();
        wrong_focus[9]["cls"] = json!("gpfocuswithin");
        assert!(project(wrong_focus).is_none());

        let mut wrong_column = evidence();
        wrong_column[7]["rect"] = json!([200.0, 314.5, 1200.0, 46.5]);
        assert!(project(wrong_column).is_none());

        let mut mixed_sections = evidence();
        mixed_sections[6]["rect"] = json!([290.0, 256.0, 1200.0, 46.5]);
        assert!(project(mixed_sections).is_none());
    }

    #[test]
    fn switch_uses_observed_bounds_not_state_or_control_payload() {
        let nodes = evidence();
        let baseline = project(nodes.clone()).unwrap();
        assert_eq!(baseline.wifi_switch.track.width(), 38.0);
        assert_eq!(baseline.wifi_switch.track.height(), 22.0);
        assert_eq!(baseline.wifi_switch.thumb.left(), 1446.0);

        let mut changed = nodes.clone();
        let count = changed.len();
        changed[count - 3]["checked"] = json!(false);
        changed[count - 3]["ariaChecked"] = json!("false");
        changed[count - 3]["onClick"] = json!({"command":"never executed"});
        assert_eq!(project(changed).unwrap(), baseline);

        let mut left = nodes.clone();
        left[count - 1]["rect"] = json!([1430.0, 114.0, 22.0, 22.0]);
        assert_eq!(project(left).unwrap().wifi_switch.thumb.left(), 1430.0);

        let mut outside = nodes.clone();
        outside[count - 1]["rect"] = json!([1420.0, 114.0, 22.0, 22.0]);
        assert!(project(outside).is_none());

        let mut duplicated = nodes.clone();
        duplicated.push(nodes[count - 3].clone());
        assert!(project(duplicated).is_none());
    }

    #[test]
    fn paint_has_redacted_row_text_and_explicit_unverified_switch_state() {
        let mut nodes = evidence();
        nodes[6]["text"] = json!("private-name-fixture-never-painted");
        nodes[6]["signal"] = json!(99);
        let capture = project(nodes).unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1536.0, 864.0));
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::scene::fixture_fonts(false, None));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            capture.paint(ui.painter(), screen, Lang::English);
        });
        let text: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            text.iter()
                .filter(|&&t| t == "Network (name hidden)")
                .count(),
            2
        );
        assert!(text.contains(&"State unverified"));
        assert!(!text.iter().any(|t| t.contains("private-name-fixture")));
    }

    #[test]
    fn zh_cn_uses_catalog_for_every_settings_label() {
        for key in label_keys() {
            let label = tr_for_language(Lang::SimplifiedChinese, key);
            assert!(
                label
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "missing zh-CN Settings translation for {key}"
            );
        }
    }
}
