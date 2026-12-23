//! Paint a read-only projection of authorized Settings DOM geometry.
//! No capture text, assets, or network/account state are deserialized.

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
        .chain([WIFI_KEY])
        .chain(SECTION_KEYS)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettingsCapture {
    rail: Rect,
    tabs: Vec<Rect>,
    panel: Rect,
    title: Rect,
    wifi_field: Rect,
    sections: [Rect; 2],
    network_fields: Vec<Rect>,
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

        for (index, (&tab, &(key, icon))) in self.tabs.iter().zip(&CATEGORIES).enumerate() {
            if !tab.intersects(body) {
                continue;
            }
            let active = index == INTERNET_INDEX;
            let ink = if active {
                w::gradient(
                    &rail_painter,
                    tab,
                    SpPalette::BLUE_8.gamma_multiply(0.4),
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
            let inset = 12.0 + 0.014 * body.width(); // Steam PageListItem CSS padding.
            rail_painter.text(
                pos2(tab.left() + inset + 11.5, tab.center().y),
                Align2::CENTER_CENTER,
                icon,
                w::font(if active { 22.0 } else { 20.0 }),
                ink,
            );
            let x = tab.left() + inset + 36.0;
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
        for (&rect, key) in self.sections.iter().zip(SECTION_KEYS) {
            draw(rect, key, w::font_medium(16.0), ink);
        }
        // Row names, signal/security indicators and switch state intentionally
        // remain absent. The metadata proves only geometry, never live state.
    }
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
