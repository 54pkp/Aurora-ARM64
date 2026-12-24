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

#[path = "settings_peer_capture.rs"]
pub(crate) mod peer;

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
const TAB_LABEL_CLASS: &str = "_4niDTAfIpKQoRx-CR_3K";
// A state document is selected independently of reference bytes. Geometry
// witnesses sizes/slots only; state is an explicit recorded appearance.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum WifiVisual {
    On,
    Off,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum AnonymousLabel {
    #[default]
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ConnectionVisual {
    Connected,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SecurityVisual {
    Neutral,
    #[default]
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SignalVisual {
    Unknown,
    #[default]
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AnonymousRowVisual {
    label: AnonymousLabel,
    connection: ConnectionVisual,
    security_glyph: SecurityVisual,
    signal_glyph: SignalVisual,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceKind {
    RecordedControlVisuals,
    // Cannot be selected by the production binary.
    #[cfg(test)]
    SyntheticTest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateViewport {
    width: u32,
    height: u32,
    dpr: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateProvenance {
    source_kind: SourceKind,
    scene: String,
    locale: String,
    viewport: StateViewport,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnonymousSettingsDocument {
    schema_version: u8,
    provenance: StateProvenance,
    wifi_appearance: WifiVisual,
    connected_rows: Vec<AnonymousRowVisual>,
    available_rows: Vec<AnonymousRowVisual>,
}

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
    tabs: Vec<RailTab>,
    panel: Rect,
    title: Rect,
    wifi_field: Rect,
    wifi_switch: SwitchAppearance,
    sections: [Rect; 2],
    network_fields: Vec<AnonymousField>,
    wifi_visual: WifiVisual,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RailTab {
    row: Rect,
    icon: Rect,
    label: Rect,
}

impl RailTab {
    fn parse(nodes: &[Node], row: Rect, width: f32, height: f32) -> Option<Self> {
        let mut labels = boxes_in(nodes, row, width, height, |n| n.has(TAB_LABEL_CLASS));
        let label = labels.pop()?;
        if !labels.is_empty() {
            return None;
        }
        let icons = root_svg_boxes(nodes, row, width, height);
        let [icon]: [Rect; 1] = icons.try_into().ok()?;
        if label.left() < icon.right() || label.height() <= 0.0 {
            return None;
        }
        Some(Self { row, icon, label })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AnonymousField {
    row: Rect,
    // A button has no proven network identity just because it lives in the
    // Internet panel. Only the pinned two-trailing-shapes signature gives
    // evidence for the anonymous network-row presentation. No shape semantics,
    // names, or values are inferred from those bounds.
    label: Option<Rect>,
    leading_marker: Option<Rect>,
    trailing_markers: Option<[Rect; 2]>,
    visual: Option<AnonymousRowVisual>,
}

impl AnonymousField {
    fn project(nodes: &[Node], row: Rect, width: f32, height: f32) -> Self {
        let glyphs = root_svg_boxes(nodes, row, width, height);
        let mut trailing: Vec<_> = glyphs
            .iter()
            .copied()
            .filter(|r| r.left() >= row.center().x)
            .collect();
        trailing.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let leading: Vec<_> = glyphs
            .iter()
            .copied()
            .filter(|r| r.left() < row.center().x)
            .collect();
        let label = if trailing.len() == 2 {
            let first = trailing[0];
            let second = trailing[1];
            // Same measured peer glyph pattern: two similarly sized square
            // boxes with space between, at the right edge of the field.
            let square = |r: Rect| (r.width() - r.height()).abs() <= 1.0;
            let matched = square(first)
                && square(second)
                && (first.width() - second.width()).abs() <= 1.0
                && first.right() <= second.left()
                && second.left() - first.right() <= 16.0
                && row.right() - second.right() <= 16.0
                && leading.len() <= 1;
            let left = leading
                .first()
                .map_or(row.left() + 12.0, |icon| icon.right() + 10.0);
            let right = first.left() - 12.0;
            (matched && right > left)
                .then(|| Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom())))
        } else {
            None
        };
        let leading_marker = label.and_then(|_| leading.first().copied());
        let trailing_markers = label.map(|_| [trailing[0], trailing[1]]);
        Self {
            row,
            label,
            leading_marker,
            trailing_markers,
            visual: label.map(|_| AnonymousRowVisual::default()),
        }
    }

    fn flow_at(self, row: Rect) -> Self {
        let left_relative = |rect: Rect| {
            Rect::from_min_size(
                pos2(
                    row.left() + rect.left() - self.row.left(),
                    row.top() + rect.top() - self.row.top(),
                ),
                rect.size(),
            )
        };
        let right_relative = |rect: Rect| {
            Rect::from_min_size(
                pos2(
                    row.right() - (self.row.right() - rect.left()),
                    row.top() + rect.top() - self.row.top(),
                ),
                rect.size(),
            )
        };
        let label = self.label.and_then(|rect| {
            let left = row.left() + rect.left() - self.row.left();
            let right = row.right() - (self.row.right() - rect.right());
            (right > left)
                .then(|| Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom())))
        });
        Self {
            row,
            label,
            leading_marker: self.leading_marker.map(left_relative),
            trailing_markers: self.trailing_markers.map(|boxes| boxes.map(right_relative)),
            visual: self.visual,
        }
    }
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

    fn flow_at(&self, old_field: Rect, field: Rect) -> Self {
        let track = Rect::from_min_size(
            pos2(
                field.right() - (old_field.right() - self.track.left()),
                field.center().y - self.track.height() * 0.5,
            ),
            self.track.size(),
        );
        let thumb = Rect::from_min_size(
            track.min + (self.thumb.min - self.track.min),
            self.thumb.size(),
        );
        Self { track, thumb }
    }

    // Observed endpoint geometry validates provenance; it is never itself
    // the state selector. Unknown deliberately has no directional thumb.
    fn agrees_with(&self, visual: WifiVisual) -> bool {
        match visual {
            WifiVisual::On => (self.thumb.right() - self.track.right()).abs() <= 0.1,
            WifiVisual::Off => (self.thumb.left() - self.track.left()).abs() <= 0.1,
            WifiVisual::Unknown => true,
        }
    }

    fn rendered_thumb(&self, visual: WifiVisual) -> Option<Rect> {
        let x = match visual {
            WifiVisual::On => self.track.right() - self.thumb.width(),
            WifiVisual::Off => self.track.left(),
            WifiVisual::Unknown => return None,
        };
        Some(Rect::from_min_size(
            pos2(x, self.track.center().y - self.thumb.height() * 0.5),
            self.thumb.size(),
        ))
    }

    fn paint(&self, p: &Painter, visual: WifiVisual) {
        let radius = (self.track.height() * 0.5).round().clamp(0.0, 255.0) as u8;
        p.rect_filled(
            self.track,
            CornerRadius::same(radius),
            if visual == WifiVisual::On {
                SpPalette::BLUE_8
            } else {
                SpPalette::SURFACE_TRANSLUCENT_15
            },
        );
        if let Some(thumb) = self.rendered_thumb(visual) {
            p.circle_filled(
                thumb.center(),
                thumb.width() * 0.5,
                SpPalette::HIGH_EMPHASIS,
            );
        }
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
    tag: String,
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
            tabs.push(RailTab::parse(nodes, rect, width, height)?);
        }
        let tab_bounds: Vec<Rect> = tabs.iter().map(|tab| tab.row).collect();
        if tabs.len() != CATEGORIES.len()
            || selected != Some(INTERNET_INDEX)
            || !in_order(&tab_bounds)
        {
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
        let field_bounds = nodes
            .iter()
            .filter(|n| n.role == "button" && n.has(FIELD_CLASS))
            .map(get)
            .collect::<Option<Vec<_>>>()?;
        if field_bounds.len() > 32
            || !in_order(&field_bounds)
            || !field_bounds.iter().all(|r| {
                within_column(panel, *r)
                    && r.top() >= sections[0].bottom()
                    && (r.bottom() <= sections[1].top() + 0.01
                        || r.top() >= sections[1].bottom() - 0.01)
            })
        {
            return None;
        }
        let network_fields: Vec<_> = field_bounds
            .into_iter()
            .map(|row| AnonymousField::project(nodes, row, width, height))
            .collect();
        if !network_fields
            .iter()
            .any(|f| f.label.is_some() && f.row.bottom() <= sections[1].top())
            || !network_fields
                .iter()
                .any(|f| f.label.is_some() && f.row.top() >= sections[1].bottom())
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
            wifi_visual: WifiVisual::Unknown,
        })
    }

    /// Bind one explicitly selected state recording to the structural capture.
    /// No raw reference digest, private value, on-click payload, or guessed
    /// signal/security state can select visual ink. Equivalent JSON yields the
    /// same result. A conflicting endpoint or row/viewport provenance fails closed.
    pub(crate) fn bind_state(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        dpr: f32,
    ) -> Result<(), &'static str> {
        let doc: AnonymousSettingsDocument = serde_json::from_slice(bytes)
            .map_err(|_| "invalid sanitized Settings state document")?;
        let p = &doc.provenance;
        match p.source_kind {
            SourceKind::RecordedControlVisuals => {}
            #[cfg(test)]
            SourceKind::SyntheticTest => {}
        }
        if doc.schema_version != 1
            || p.scene != "settings.internet.default"
            || !p.locale.eq_ignore_ascii_case("zh-CN")
            || p.viewport.width != width
            || p.viewport.height != height
            || !p.viewport.dpr.is_finite()
            || (p.viewport.dpr - dpr).abs() > 0.0001
            || !self.wifi_switch.agrees_with(doc.wifi_appearance)
        {
            return Err("sanitized Settings state disagrees with capture provenance");
        }
        let mut connected = doc.connected_rows.iter();
        let mut available = doc.available_rows.iter();
        let mut assignment = Vec::new();
        for (index, field) in self.network_fields.iter().enumerate() {
            if field.label.is_none() {
                continue; // unclassified buttons are never promoted to networks
            }
            let first_group = field.row.bottom() <= self.sections[1].top();
            let visual = if first_group {
                connected.next()
            } else {
                available.next()
            }
            .ok_or("sanitized Settings row count disagrees with capture")?;
            if visual.connection == ConnectionVisual::Connected
                && (!first_group || field.leading_marker.is_none())
            {
                return Err("connected marker lacks recorded structural evidence");
            }
            if (visual.security_glyph == SecurityVisual::Neutral
                || visual.signal_glyph == SignalVisual::Unknown)
                && field.trailing_markers.is_none()
            {
                return Err("peer marker lacks recorded structural evidence");
            }
            assignment.push((index, *visual));
        }
        if connected.next().is_some() || available.next().is_some() {
            return Err("sanitized Settings row count disagrees with capture");
        }
        for (index, visual) in assignment {
            self.network_fields[index].visual = Some(visual);
        }
        self.wifi_visual = doc.wifi_appearance;
        Ok(())
    }

    // Independent TC-3 row flow. The evidence parser establishes which
    // components exist and their intrinsic CSS sizes, not absolute paint
    // coordinates. Calculate columns, insets and sequential rows anew.
    fn flow(&self, body: Rect) -> Self {
        let rail_width = rail_width_for(body.width());
        let rail = Rect::from_min_max(body.min, pos2(body.left() + rail_width, body.bottom()));
        let panel = Rect::from_min_max(pos2(rail.right(), body.top()), body.max);
        let pad = (body.width() * 0.028).min(panel.width() * 0.20);
        let content_w = (panel.width() - 2.0 * pad).clamp(1.0, 1100.0);
        let x = panel.center().x - content_w * 0.5;
        let field = |y, h| Rect::from_min_size(pos2(x, y), vec2(content_w, h));
        let title = field(body.top() + 24.0, self.title.height());
        let wifi_field = field(title.bottom() + 10.0, self.wifi_field.height());
        let first_section = field(wifi_field.bottom() + 24.0, self.sections[0].height());
        let mut second_section = first_section;
        let mut y = first_section.bottom();
        let mut second = false;
        let mut network_fields = Vec::with_capacity(self.network_fields.len());
        for prior in &self.network_fields {
            if !second && prior.row.top() >= self.sections[1].bottom() {
                // Previous iteration reserved the 6 CSS px card gap. Section
                // spacing is 24 CSS px, so only its remaining 18 px is added.
                second_section = field(y + 18.0, self.sections[1].height());
                y = second_section.bottom();
                second = true;
            }
            let row = field(y, prior.row.height());
            network_fields.push(prior.flow_at(row));
            y = row.bottom() + 6.0;
        }

        let pad_rail = (12.0 + 0.014 * body.width()).min(rail.width() * 0.22);
        let mut y = rail.top();
        let mut tabs = Vec::with_capacity(self.tabs.len());
        for (index, tab) in self.tabs.iter().enumerate() {
            // TC-3's documented category groups; measured group-gap size is
            // intrinsic spacing rather than a pinned position.
            if matches!(index, 4 | 12) {
                y += (tab.row.top() - self.tabs[index - 1].row.bottom()).clamp(0.0, 24.0);
            }
            let row = Rect::from_min_size(pos2(rail.left(), y), vec2(rail.width(), 42.0));
            let zoom = if index == INTERNET_INDEX { 1.1 } else { 1.0 };
            let origin = rail.width() * 0.12;
            let offset = |v| rail.left() + origin + (v - origin) * zoom;
            let icon = Rect::from_center_size(
                pos2(offset(pad_rail) + 11.5, row.center().y),
                tab.icon.size(),
            );
            let label_left = offset(pad_rail + 36.0);
            let label = Rect::from_min_max(
                pos2(label_left, row.center().y - tab.label.height() * 0.5),
                pos2(
                    (rail.right() - pad_rail).max(label_left + 1.0),
                    row.center().y + tab.label.height() * 0.5,
                ),
            );
            tabs.push(RailTab { row, icon, label });
            y = row.bottom();
        }
        Self {
            rail,
            tabs,
            panel,
            title,
            wifi_field,
            wifi_switch: self.wifi_switch.flow_at(self.wifi_field, wifi_field),
            sections: [first_section, second_section],
            network_fields,
            wifi_visual: self.wifi_visual,
        }
    }

    pub(crate) fn paint(&self, p: &Painter, body: Rect, lang: Lang) {
        self.flow(body).paint_layout(p, body, lang);
    }

    fn paint_layout(&self, p: &Painter, body: Rect, lang: Lang) {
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
            let gap = pair[1].row.top() - pair[0].row.bottom();
            if gap >= 8.0 {
                let y = pair[0].row.bottom() + gap * 0.5;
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
            let row = tab.row;
            if !row.intersects(body) {
                continue;
            }
            let active = index == INTERNET_INDEX;
            let ink = if active {
                w::gradient(
                    &rail_painter,
                    row,
                    SpPalette::ACTIVE_TAB_BLUE_40,
                    Color32::TRANSPARENT,
                    true,
                );
                rail_painter.rect_filled(
                    Rect::from_min_size(row.min, vec2(1.0, row.height())),
                    CornerRadius::ZERO,
                    SpPalette::BLUE_8,
                );
                SpPalette::HIGH_EMPHASIS
            } else {
                SpPalette::GREYNEUTRAL_12
            };
            // The actual label/icon boxes already contain focus growth. Use
            // them directly in CSS coordinates, not a second inferred zoom.
            if active {
                // Static Internet category silhouette, not a signal-level icon.
                paint_internet_category(&rail_painter, tab.icon, ink);
            } else {
                rail_painter.text(
                    tab.icon.center(),
                    Align2::CENTER_CENTER,
                    icon,
                    w::font(tab.icon.width().min(tab.icon.height())),
                    ink,
                );
            }
            paint::line(
                &rail_painter,
                pos2(tab.label.left(), tab.label.center().y),
                Align2::LEFT_CENTER,
                tr_for_language(lang, key),
                w::font(16.0 * (tab.label.height() / 22.0).clamp(0.5, 2.0)),
                ink,
                tab.label.width(),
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

        for row in self
            .network_fields
            .iter()
            .map(|f| f.row)
            .chain(std::iter::once(self.wifi_field))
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
        let switch_left = self.wifi_switch.track.left() - 12.0;
        let status_width = switch_left - self.wifi_field.center().x;
        let state_label = tr_for_language(lang, WIFI_UNVERIFIED_KEY);
        let state_font = w::font(16.0);
        // Never paint a possibly ambiguous switch by itself when the explicit
        // unverified label cannot fit in the measured body.
        let state_galley = panel_painter.layout_no_wrap(
            state_label.to_owned(),
            state_font.clone(),
            SpPalette::GREYNEUTRAL_12,
        );
        if status_width >= state_galley.size().x {
            self.wifi_switch.paint(&panel_painter, self.wifi_visual);
            paint::line(
                &panel_painter,
                pos2(switch_left, self.wifi_field.center().y),
                Align2::RIGHT_CENTER,
                state_label,
                state_font,
                SpPalette::GREYNEUTRAL_12,
                status_width,
            );
        }

        for field in &self.network_fields {
            if let (Some(label), Some(visual)) = (
                field.label.filter(|label| label.intersects(body)),
                field.visual,
            ) {
                match visual.label {
                    AnonymousLabel::Hidden => {
                        draw(label, ANONYMOUS_NETWORK_KEY, w::font(16.0), ink)
                    }
                }
                if visual.connection == ConnectionVisual::Connected
                    && let Some(marker) = field.leading_marker
                {
                    panel_painter.text(
                        marker.center(),
                        Align2::CENTER_CENTER,
                        icons::CHECK,
                        w::font(marker.height()),
                        SpPalette::PLAY_GREEN,
                    );
                }
                if let Some([security_mark, signal_mark]) = field.trailing_markers {
                    // These are explicit silhouette roles, not security/strength
                    // values. The native signal painter receives only unknown.
                    if visual.security_glyph == SecurityVisual::Neutral {
                        panel_painter.text(
                            security_mark.center(),
                            Align2::CENTER_CENTER,
                            icons::LOCK_SIMPLE,
                            w::font(security_mark.height()),
                            SpPalette::GREYNEUTRAL_10,
                        );
                    }
                    if visual.signal_glyph == SignalVisual::Unknown {
                        super::paint_odin_wifi_icon(&panel_painter, signal_mark, None, 1.0);
                    }
                }
            }
        }
        for (&rect, key) in self.sections.iter().zip(SECTION_KEYS) {
            draw(rect, key, w::font_medium(16.0), ink);
        }
        // SSIDs and signal/security/connection fields remain absent. The
        // repeated labels are deliberate redaction text, not invented names.
    }
}

fn rail_width_for(width: f32) -> f32 {
    (width * 0.20).max(240.0).min(width * 0.65)
}

/// TC-3 PagedSettings panes extend under the transparent global header.
/// This is the same independent column rule as the body, not a gold texture.
pub(crate) fn paint_header_backdrop(p: &Painter, bar: Rect) {
    let split = bar.left() + rail_width_for(bar.width());
    p.rect_filled(
        Rect::from_min_max(bar.min, pos2(split, bar.bottom())),
        CornerRadius::ZERO,
        SpPalette::PROPERTIES_NAV_BG,
    );
    p.rect_filled(
        Rect::from_min_max(pos2(split, bar.top()), bar.max),
        CornerRadius::ZERO,
        SpPalette::PROPERTIES_CONTENT_BG,
    );
}

fn paint_internet_category(p: &Painter, rect: Rect, ink: Color32) {
    // The launcher category's constant three arcs (no connectivity state).
    let u = rect.width().min(rect.height()) / 20.0;
    let xy = |x: f32, y: f32| rect.min + vec2(x, y) * u;
    for radius in [6.8, 11.3, 15.8] {
        let points = (0..=12)
            .map(|step| {
                let a = std::f32::consts::FRAC_PI_2 * step as f32 / 12.0;
                xy(1.7 + radius * a.sin(), 18.1 - radius * a.cos())
            })
            .collect();
        p.add(egui::Shape::line(points, egui::Stroke::new(2.0 * u, ink)));
    }
    p.circle_filled(xy(3.6, 16.2), 1.9 * u, ink);
}

fn contains_box(outer: Rect, inner: Rect) -> bool {
    inner.left() >= outer.left() - 0.01
        && inner.right() <= outer.right() + 0.01
        && inner.top() >= outer.top() - 0.01
        && inner.bottom() <= outer.bottom() + 0.01
}

fn boxes_in(
    nodes: &[Node],
    outer: Rect,
    width: f32,
    height: f32,
    matches: impl Fn(&Node) -> bool,
) -> Vec<Rect> {
    nodes
        .iter()
        .filter(|n| matches(n))
        .filter_map(|n| n.rect(width, height))
        .filter(|r| contains_box(outer, *r))
        .collect()
}

fn root_svg_boxes(nodes: &[Node], outer: Rect, width: f32, height: f32) -> Vec<Rect> {
    let boxes = boxes_in(nodes, outer, width, height, |n| n.tag == "svg");
    let area = |r: Rect| r.width() * r.height();
    // A nested SVG (e.g. the Downloads rail glyph) belongs to the outer
    // silhouette. Counting it as a peer would misclassify the control.
    boxes
        .iter()
        .copied()
        .filter(|r| {
            !boxes
                .iter()
                .any(|q| area(*q) > area(*r) && contains_box(*q, *r))
        })
        .collect()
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

/// Synthetic structural evidence for tests of the public layout-set loader.
#[cfg(test)]
pub(crate) fn synthetic_nodes_for_tests() -> Vec<serde_json::Value> {
    tests::evidence()
}

#[cfg(test)]
pub(crate) fn synthetic_state_for_tests() -> serde_json::Value {
    tests::state_document("on", "connected")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn node(role: &str, class: &str, rect: [f32; 4]) -> Value {
        json!({"role": role, "tag": "div", "cls": class, "rect": rect})
    }

    fn svg(rect: [f32; 4]) -> Value {
        json!({"tag": "svg", "rect": rect})
    }

    pub(super) fn evidence() -> Vec<Value> {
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
        for index in 0..CATEGORIES.len() {
            let y = 40.0 + index as f32 * 42.0;
            nodes.push(svg([32.5, y + 11.0, 20.0, 20.0]));
            nodes.push(node("", TAB_LABEL_CLASS, [68.5, y + 10.0, 171.5, 22.0]));
        }
        // Nested SVG is not counted as a different rail icon.
        nodes.push(svg([37.0, 40.0 + 14.0 * 42.0 + 14.0, 10.5, 11.0]));
        for y in [208.0, 314.5] {
            nodes.push(svg([1420.0, y + 9.0, 24.0, 24.0]));
            nodes.push(svg([1452.0, y + 9.0, 24.0, 24.0]));
        }
        nodes.push(svg([302.0, 221.0, 20.0, 20.0]));
        // A button with no observed network glyph structure is not a network.
        nodes.push(node("button", FIELD_CLASS, [290.0, 367.0, 1200.0, 44.0]));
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
        assert_eq!(projected.network_fields.len(), 3);
        assert_eq!(projected.network_fields[1].row.top(), 314.5);
        assert_eq!(projected.network_fields[0].label.unwrap().left(), 332.0);
        assert_eq!(projected.network_fields[1].label.unwrap().left(), 302.0);
        assert!(projected.network_fields[2].label.is_none());
        assert_eq!(projected.tabs[0].label.left(), 68.5);
        assert_eq!(projected.tabs[14].icon.width(), 20.0);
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
    fn missing_rail_label_or_network_peer_geometry_fails_closed() {
        let mut missing = evidence();
        missing.retain(|n| {
            n["cls"].as_str() != Some(TAB_LABEL_CLASS) || n["rect"][1].as_f64() != Some(50.0)
        });
        assert!(project(missing).is_none());

        let mut no_peer = evidence();
        no_peer
            .retain(|n| n["tag"].as_str() != Some("svg") || n["rect"][0].as_f64() != Some(1452.0));
        assert!(project(no_peer).is_none());

        // More unidentified button geometry is not promoted to a network row.
        let mut unknown = evidence();
        unknown.push(node("button", FIELD_CLASS, [290.0, 417.0, 1200.0, 44.0]));
        let capture = project(unknown).unwrap();
        assert_eq!(
            capture
                .network_fields
                .iter()
                .filter(|f| f.label.is_some())
                .count(),
            2
        );
        assert_eq!(
            capture
                .network_fields
                .iter()
                .filter(|f| f.label.is_none())
                .count(),
            2
        );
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
        let mut out = ctx.run_ui(input, |ui| {
            capture.paint(ui.painter(), screen, Lang::English);
        });
        out.textures_delta.clear(); // This assertion reads shapes, not a rendered frame.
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
    fn independent_flow_changes_with_viewport_without_claiming_recorded_visuals() {
        let capture = project(evidence()).unwrap();
        assert_eq!(capture.wifi_visual, WifiVisual::Unknown);
        let first = capture.flow(Rect::from_min_size(pos2(0.0, 40.0), vec2(1353.5, 679.5)));
        let second = capture.flow(Rect::from_min_size(pos2(0.0, 40.0), vec2(1536.0, 782.5)));
        assert!((first.rail.width() - 270.7).abs() < 0.1);
        assert!((second.rail.width() - 307.2).abs() < 0.1);
        assert!(second.title.left() > first.title.left());
        assert_eq!(first.network_fields[0].row.top(), 208.0);
        assert_eq!(first.network_fields[1].row.top(), 314.5);
        assert!(first.network_fields[2].label.is_none());
        assert_eq!(second.wifi_visual, WifiVisual::Unknown);
    }

    pub(super) fn state_document(wifi: &str, connection: &str) -> Value {
        let row = |mark| {
            json!({
                "label": "hidden", "connection": mark,
                "security_glyph": "neutral", "signal_glyph": "unknown",
            })
        };
        json!({
            "schema_version": 1,
            "provenance": {
                "source_kind": "synthetic_test", "scene":"settings.internet.default", "locale":"zh-CN",
                "viewport":{"width":1536,"height":864,"dpr":1.25},
            },
            "wifi_appearance": wifi,
            "connected_rows":[row(connection)],
            "available_rows":[row("unknown")],
        })
    }

    fn bind(capture: &mut SettingsCapture, doc: &Value) -> Result<(), &'static str> {
        capture.bind_state(&serde_json::to_vec(doc).unwrap(), 1536, 864, 1.25)
    }

    #[test]
    fn state_binding_is_independent_of_equivalent_layout_serialization() {
        let doc = state_document("on", "connected");
        let mut compact = project(evidence()).unwrap();
        let different_serialization =
            serde_json::to_vec_pretty(&json!({"nodes": evidence()})).unwrap();
        let mut pretty = SettingsCapture::parse(&different_serialization, 1536.0, 864.0).unwrap();
        bind(&mut compact, &doc).unwrap();
        bind(&mut pretty, &doc).unwrap();
        assert_eq!(compact, pretty);
        assert_eq!(compact.wifi_visual, WifiVisual::On);
        assert_eq!(
            compact
                .wifi_switch
                .rendered_thumb(WifiVisual::On)
                .unwrap()
                .right(),
            compact.wifi_switch.track.right()
        );
        assert_eq!(
            compact.network_fields[0].visual.unwrap().connection,
            ConnectionVisual::Connected
        );
        assert_eq!(
            compact.network_fields[1].visual.unwrap().signal_glyph,
            SignalVisual::Unknown
        );
        assert!(compact.network_fields[2].visual.is_none());
    }

    #[test]
    fn off_and_unknown_do_not_infer_state_from_layout_thumb_or_peer_slots() {
        let mut nodes = evidence();
        let count = nodes.len();
        nodes[count - 1]["rect"] = json!([1430.0, 114.0, 22.0, 22.0]);
        let mut off = project(nodes).unwrap();
        bind(&mut off, &state_document("off", "unknown")).unwrap();
        assert_eq!(off.wifi_visual, WifiVisual::Off);
        assert_eq!(
            off.wifi_switch
                .rendered_thumb(off.wifi_visual)
                .unwrap()
                .left(),
            off.wifi_switch.track.left()
        );
        assert_eq!(
            off.network_fields[0].visual.unwrap().connection,
            ConnectionVisual::Unknown
        );
        assert!(
            off.wifi_switch
                .rendered_thumb(WifiVisual::Unknown)
                .is_none()
        );

        let mut unknown = project(evidence()).unwrap();
        assert_eq!(unknown.wifi_visual, WifiVisual::Unknown);
        assert!(
            unknown
                .wifi_switch
                .rendered_thumb(unknown.wifi_visual)
                .is_none()
        );
        assert_eq!(
            unknown.network_fields[0].visual.unwrap().security_glyph,
            SecurityVisual::Hidden
        );
        bind(&mut unknown, &state_document("unknown", "unknown")).unwrap();
        assert_eq!(
            unknown.network_fields[0].visual.unwrap().connection,
            ConnectionVisual::Unknown
        );
        assert!(
            unknown
                .wifi_switch
                .rendered_thumb(unknown.wifi_visual)
                .is_none()
        );
    }

    #[test]
    fn painter_uses_independent_on_off_connected_and_unknown_visuals() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1536.0, 864.0));
        let mut on = project(evidence()).unwrap();
        bind(&mut on, &state_document("on", "connected")).unwrap();
        let mut left = evidence();
        let count = left.len();
        left[count - 1]["rect"] = json!([1430.0, 114.0, 22.0, 22.0]);
        let mut off = project(left).unwrap();
        bind(&mut off, &state_document("off", "unknown")).unwrap();
        let unknown = project(evidence()).unwrap();
        for (capture, expect_on, expect_check, expect_peer) in [
            (on, true, true, true),
            (off, false, false, true),
            (unknown, false, false, false),
        ] {
            let track = capture.flow(screen).wifi_switch.track;
            let ctx = egui::Context::default();
            ctx.set_fonts(crate::scene::fixture_fonts(false, None));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                capture.paint(ui.painter(), screen, Lang::English)
            });
            out.textures_delta.clear();
            let fill = out
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Rect(r) if r.rect == track => Some(r.fill),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                fill,
                if expect_on {
                    SpPalette::BLUE_8
                } else {
                    SpPalette::SURFACE_TRANSLUCENT_15
                }
            );
            let labels: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|item| match &item.shape {
                    egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels.contains(&icons::CHECK), expect_check);
            assert_eq!(labels.contains(&icons::LOCK_SIMPLE), expect_peer);
            assert_eq!(
                labels
                    .iter()
                    .filter(|&&s| s == "Network (name hidden)")
                    .count(),
                2
            );
            assert!(labels.contains(&"State unverified"));
        }
    }

    #[test]
    fn sanitized_state_rejects_private_extra_fields_and_conflicting_provenance() {
        let mut capture = project(evidence()).unwrap();
        let mut doc = state_document("on", "connected");
        doc["connected_rows"][0]["ssid"] = json!("never accepted");
        assert!(bind(&mut capture, &doc).is_err());
        let mut doc = state_document("on", "connected");
        doc["provenance"]["viewport"]["dpr"] = json!(1.42);
        assert!(bind(&mut capture, &doc).is_err());
        let mut doc = state_document("on", "connected");
        doc["available_rows"] = json!([]);
        assert!(bind(&mut capture, &doc).is_err());
        assert!(bind(&mut capture, &state_document("off", "unknown")).is_err());
        let mut doc = state_document("on", "connected");
        doc["available_rows"][0]["connection"] = json!("connected");
        assert!(bind(&mut capture, &doc).is_err());
        assert_eq!(capture.wifi_visual, WifiVisual::Unknown);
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
