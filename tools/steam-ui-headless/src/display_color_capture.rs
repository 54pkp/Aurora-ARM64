//! Read-only narrow projection of the observed Display parent color entry.
//! This is not the uncaptured /colorsettings page, and no hardware value or
//! interaction is represented. Only intrinsic structural geometry is read.

use super::{paint, w};
use crate::steam_skin::SpPalette;
use egui::{Align2, CornerRadius, Painter, Rect, pos2, vec2};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

const FIELD: &str = "eKmEXJCm_lgme24Fp_HWt";
const ENTRY_BUTTON: &str = "_3epr8QYWw_FqFgMx38YEEm";
const ENTRY_KEY: &str = "Adjust Display Colors";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayColorCapture {
    title_height: f32,
    before_heights: [f32; 2],
    card_height: f32,
    button_width: f32,
    button_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Flow {
    rail: Rect,
    pane: Rect,
    title: Rect,
    card: Rect,
    button: Rect,
}

#[derive(Deserialize)]
struct Layout {
    nodes: Vec<Node>,
}
#[derive(Deserialize)]
struct Node {
    #[serde(default)]
    tag: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    cls: String,
    rect: [f32; 4],
}
impl Node {
    fn has(&self, word: &str) -> bool {
        self.cls.split_ascii_whitespace().any(|x| x == word)
    }
    fn bounds(&self, width: f32, height: f32) -> Option<Rect> {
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

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceKind {
    RecordedParentEntry,
    #[cfg(test)]
    SyntheticTest,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Entry {
    AdjustDisplayColors,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Appearance {
    Secondary,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Unknown {
    Unknown,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Withheld {
    Withheld,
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
struct Observation {
    schema_version: u8,
    source_kind: SourceKind,
    scene: String,
    locale: String,
    viewport: Viewport,
    entry: Entry,
    appearance: Appearance,
    navigation: Unknown,
    hardware_values: Withheld,
}

fn inside(outer: Rect, inner: Rect) -> bool {
    inner.left() >= outer.left() - 0.01
        && inner.right() <= outer.right() + 0.01
        && inner.top() >= outer.top() - 0.01
        && inner.bottom() <= outer.bottom() + 0.01
}

impl DisplayColorCapture {
    /// The independent document contains only an observed public entry and
    /// appearance, never a setting, device identity or claimed route action.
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
            .is_some_and(|x| x.ends_with(".display-entry-state.json"))
        {
            return Err("expected explicit anonymous Display entry state file");
        }
        let file = File::open(path).map_err(|_| "cannot open Display entry state")?;
        let meta = file
            .metadata()
            .map_err(|_| "cannot inspect Display entry state")?;
        if !meta.is_file() || meta.len() > 8192 {
            return Err("expected bounded regular Display entry state file");
        }
        let mut bytes = Vec::new();
        file.take(8193)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read Display entry state")?;
        if bytes.len() > 8192 {
            return Err("Display entry state too large");
        }
        Self::parse(layout, &bytes, width, height, dpr)
    }

    fn parse(
        layout: &[u8],
        state: &[u8],
        width: u32,
        height: u32,
        dpr: f32,
    ) -> Result<Self, &'static str> {
        let state: Observation =
            serde_json::from_slice(state).map_err(|_| "invalid anonymous Display entry schema")?;
        match state.source_kind {
            SourceKind::RecordedParentEntry => {}
            #[cfg(test)]
            SourceKind::SyntheticTest => {}
        }
        let (
            Entry::AdjustDisplayColors,
            Appearance::Secondary,
            Unknown::Unknown,
            Withheld::Withheld,
        ) = (
            state.entry,
            state.appearance,
            state.navigation,
            state.hardware_values,
        );
        if state.schema_version != 1
            || state.scene != "settings.display.default"
            || !state.locale.eq_ignore_ascii_case("zh-CN")
            || state.viewport.width != width
            || state.viewport.height != height
            || !state.viewport.dpr.is_finite()
            || (state.viewport.dpr - dpr).abs() > 0.0001
        {
            return Err("Display entry state provenance mismatch");
        }
        let parsed: Layout =
            serde_json::from_slice(layout).map_err(|_| "invalid Display structural layout")?;
        let nodes = &parsed.nodes;
        if nodes.len() > 4096 {
            return Err("too many Display layout nodes");
        }
        let bounds = |node: &Node| node.bounds(width as f32, height as f32);
        let tabs: Vec<_> = nodes.iter().filter(|n| n.role == "tab").collect();
        let focus: Vec<_> = tabs
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.has("gpfocus").then_some(i))
            .collect();
        if tabs.len() != 17 || focus != [4] {
            return Err("expected observed Display category focus");
        }
        let unique = |nodes: Vec<&Node>| -> Option<Rect> {
            if nodes.len() != 1 {
                return None;
            }
            bounds(nodes[0])
        };
        let panel = unique(
            nodes
                .iter()
                .filter(|n| n.role == "tabpanel" && n.has("DialogContent"))
                .collect(),
        )
        .ok_or("missing Display panel")?;
        let title = unique(
            nodes
                .iter()
                .filter(|n| n.role == "heading" && n.has("DialogHeader"))
                .collect(),
        )
        .filter(|r| inside(panel, *r))
        .ok_or("missing Display title")?;
        let button = unique(
            nodes
                .iter()
                .filter(|n| {
                    n.tag == "button"
                        && n.role == "button"
                        && n.has(ENTRY_BUTTON)
                        && n.has("DialogButton")
                        && n.has("Secondary")
                })
                .collect(),
        )
        .filter(|r| inside(panel, *r))
        .ok_or("missing observed color entry button")?;
        let mut cards: Vec<_> = nodes
            .iter()
            .filter(|n| n.has(FIELD))
            .filter_map(bounds)
            .filter(|r| inside(panel, *r))
            .collect();
        cards.sort_by(|a, b| a.top().total_cmp(&b.top()));
        let owners: Vec<_> = cards
            .iter()
            .copied()
            .filter(|r| inside(*r, button))
            .collect();
        if owners.len() != 1 {
            return Err("color entry must have a unique owning card");
        }
        let card = owners[0];
        let before: Vec<_> = cards
            .into_iter()
            .filter(|r| r.bottom() <= card.top() + 0.01)
            .collect();
        if before.len() != 2
            || before[0].top() < title.bottom() - 0.01
            || before[0].bottom() > before[1].top() + 0.01
            || (button.right() + 12.0 - card.right()).abs() > 1.0
            || (button.height() + 24.0 - card.height()).abs() > 1.0
            || (button.center().y - card.center().y).abs() > 1.0
        {
            return Err("color entry intrinsic row structure mismatch");
        }
        // Only intrinsic sizes survive; absolute measured x/y and all text
        // fields are discarded. TC-3 flow lays out the narrow ROI anew.
        Ok(Self {
            title_height: title.height(),
            before_heights: [before[0].height(), before[1].height()],
            card_height: card.height(),
            button_width: button.width(),
            button_height: button.height(),
        })
    }

    fn flow(self, screen: Rect) -> Flow {
        let rail_width = (screen.width() * 0.20)
            .max(240.0)
            .min(screen.width() * 0.65);
        let rail = Rect::from_min_max(
            screen.min,
            pos2(screen.left() + rail_width, screen.bottom()),
        );
        let pane = Rect::from_min_max(pos2(rail.right(), screen.top()), screen.max);
        let pad = (screen.width() * 0.028).min(pane.width() * 0.20);
        let content = (pane.width() - 2.0 * pad).clamp(1.0, 1100.0);
        let x = pane.center().x - content * 0.5;
        let title = Rect::from_min_size(
            pos2(x, screen.top() + 40.0 + 24.0),
            vec2(content, self.title_height),
        );
        let y = title.bottom()
            + 10.0
            + self
                .before_heights
                .into_iter()
                .map(|h| h + 6.0)
                .sum::<f32>();
        let card = Rect::from_min_size(pos2(x, y), vec2(content, self.card_height));
        let button = Rect::from_min_size(
            pos2(
                card.right() - 12.0 - self.button_width,
                card.center().y - self.button_height * 0.5,
            ),
            vec2(self.button_width, self.button_height),
        );
        Flow {
            rail,
            pane,
            title,
            card,
            button,
        }
    }

    pub(crate) fn paint(self, p: &Painter, screen: Rect, lang: Lang) {
        let f = self.flow(screen);
        let p = p.with_clip_rect(screen);
        p.rect_filled(f.rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
        p.rect_filled(f.pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
        paint::line(
            &p,
            pos2(f.title.left(), f.title.center().y),
            Align2::LEFT_CENTER,
            tr_for_language(lang, "Display"),
            w::font_bold(22.0),
            SpPalette::HIGH_EMPHASIS,
            f.title.width(),
        );
        // Only the observed entry card and Secondary caption are present.
        // Other controls, current values, navigation and the child page stay absent.
        p.rect_filled(f.card, CornerRadius::same(2), SpPalette::GREYNEUTRAL_6);
        p.rect_filled(
            f.button,
            CornerRadius::same(2),
            SpPalette::SURFACE_TRANSLUCENT_15,
        );
        paint::line(
            &p,
            f.button.center(),
            Align2::CENTER_CENTER,
            tr_for_language(lang, ENTRY_KEY),
            w::font(16.0),
            SpPalette::HIGH_EMPHASIS,
            (f.button.width() - 20.0).max(1.0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn node(tag: &str, role: &str, cls: &str, rect: [f32; 4]) -> Value {
        json!({"tag":tag,"role":role,"cls":cls,"rect":rect})
    }
    fn layout() -> Value {
        let mut nodes = vec![
            node(
                "div",
                "tabpanel",
                "DialogContent",
                [270.5, 0.0, 1083.0, 761.5],
            ),
            node(
                "div",
                "heading",
                "DialogHeader",
                [308.5, 64.0, 1007.0, 28.0],
            ),
            node("div", "", FIELD, [308.5, 102.0, 1007.0, 74.0]),
            node("div", "", FIELD, [308.5, 182.0, 1007.0, 46.0]),
            node("div", "", FIELD, [308.5, 234.0, 1007.0, 64.0]),
            node(
                "button",
                "button",
                &format!("{ENTRY_BUTTON} DialogButton Secondary"),
                [1143.5, 246.0, 160.0, 40.0],
            ),
        ];
        for i in 0..17 {
            nodes.push(node(
                "div",
                "tab",
                if i == 4 { "gpfocus" } else { "" },
                [0.0, 40.0 + (i as f32) * 42.0, 270.5, 42.0],
            ));
        }
        json!({"nodes":nodes})
    }
    fn state() -> Value {
        json!({"schema_version":1,"source_kind":"synthetic_test",
            "scene":"settings.display.default","locale":"zh-CN","viewport":{"width":1353,"height":761,"dpr":1.42},
            "entry":"adjust_display_colors","appearance":"secondary","navigation":"unknown","hardware_values":"withheld"})
    }
    fn parse(l: Value, s: Value) -> Result<DisplayColorCapture, &'static str> {
        DisplayColorCapture::parse(
            &serde_json::to_vec(&l).unwrap(),
            &serde_json::to_vec(&s).unwrap(),
            1353,
            761,
            1.42,
        )
    }
    #[test]
    fn measured_entry_flows_from_intrinsic_sizes_and_ignores_raw_text() {
        let l = layout();
        let s = state();
        let projection = parse(l.clone(), s.clone()).unwrap();
        let mut changed = l.clone();
        changed["nodes"][2]["text"] = json!("unverified hardware value never painted");
        assert_eq!(parse(changed, s.clone()).unwrap(), projection);
        assert_eq!(
            DisplayColorCapture::parse(
                &serde_json::to_vec_pretty(&l).unwrap(),
                &serde_json::to_vec_pretty(&s).unwrap(),
                1353,
                761,
                1.42
            )
            .unwrap(),
            projection
        );
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let f = projection.flow(screen);
        assert_eq!(f.card.top(), 234.0);
        assert_eq!(f.button.top(), 246.0);
        assert_eq!((f.button.width(), f.button.height()), (160.0, 40.0));
        assert!((f.card.left() - 308.5).abs() < 0.5);
        let alternate = projection.flow(Rect::from_min_size(pos2(0.0, 0.0), vec2(1536.0, 864.0)));
        assert!(alternate.card.left() > f.card.left());
    }
    #[test]
    fn fails_closed_missing_button_mixed_scene_or_hardware_values() {
        let mut l = layout();
        l["nodes"][5]["cls"] = json!("DialogButton Secondary");
        assert!(parse(l, state()).is_err());
        let mut s = state();
        s["scene"] = json!("settings.colorsettings");
        assert!(parse(layout(), s).is_err());
        let mut s = state();
        s["navigation"] = json!("opens_colorsettings");
        assert!(parse(layout(), s).is_err());
        let mut s = state();
        s["temperature"] = json!(6500);
        assert!(parse(layout(), s).is_err());
    }
    #[test]
    fn painter_projects_public_caption_only_no_unproven_values() {
        let cap = parse(layout(), state()).unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::scene::fixture_fonts(false, None));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| cap.paint(ui.painter(), screen, Lang::English),
        );
        out.textures_delta.clear();
        let labels: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Display", "Adjust Display Colors"]);
        assert_eq!(
            tr_for_language(Lang::SimplifiedChinese, ENTRY_KEY),
            "\u{8c03}\u{6574}\u{663e}\u{793a}\u{5668}\u{989c}\u{8272}"
        );
    }
}
