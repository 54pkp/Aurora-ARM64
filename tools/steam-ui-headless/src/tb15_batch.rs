//! Projection diagnostics for the original QA84/85/86 ordinal slice 08-14.
//! The capture images and witness schema are deliberately not inputs to paint.
use crate::{CaptureCanvas, FixtureSet, FixtureTexture, RenderOnly, Scene};
use crate::scene::{GlyphFamily, SteamGlyph, library_backplate_paint as gallery,
    paint_tb15_resting_card, snapshot_scale};
use egui::{Painter, Rect};
use i18n::{Lang, tr_for_language};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{error::Error, fs::{self, File, OpenOptions}, io::{Read, Write}, path::Path};

const SCENES_SHA: &str = "9c7b24d219591e5266fa51a7158641072802a8e77abe19fca87000dc294b0ec8";
const FIXTURE_SHA: &str = "cd22ad016219090aaf18076c7ae208e2aad49dad9a5ee7f81e750bc941046448";
const ROWS: [(&str, &str, Option<usize>, usize); 7] = [
    ("downloads", "downloads", None, 0),
    ("tab.allgames", "tab.allgames", Some(1), 9),
    ("tab.collections", "tab.collections", None, 0),
    ("tab.favorites", "tab.favorites", Some(3), 9),
    ("tab.greatondeck", "tab.greatondeck", Some(0), 11),
    ("tab.installed", "tab.installed", Some(2), 12),
    ("tab.nonsteam", "tab.nonsteam", None, 0),
];

#[derive(Clone, Copy)]
pub(crate) struct Projection {
    active: usize,
    slots: [Option<usize>; 12],
}

#[derive(Deserialize)]
struct Bundle {
    scenes: [Row; 7],
}

#[derive(Deserialize)]
struct Row {
    ordinal: u8,
    scene: String,
    page_state: String,
    locale: String,
    viewport_css: [u16; 2],
    resolution: [u16; 2],
    dpr: f32,
    scroll_xy: [f32; 2],
    png_sha256: String,
    layout_sha256: String,
    front_cards: Vec<Card>,
}

#[derive(Deserialize)]
struct Card {
    appid: Option<u32>,
    x: f32,
    y: f32,
    status: String,
    fixture_path: Option<String>,
    required_slot: Option<String>,
    fixture_bytes: Option<usize>,
    fixture_sha256: Option<String>,
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn strict_bundle(path: &Path) -> Result<Bundle, Box<dyn Error>> {
    let f = File::open(path)?;
    if !f.metadata()?.is_file() {
        return Err("TB1.5 evidence must be a regular file".into());
    }
    let mut bytes = Vec::new();
    f.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 || sha(&bytes) != SCENES_SHA {
        return Err("TB1.5 archive manifest is not the pinned W52CI I2 snapshot".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn geometry_matches(card: &Card, index: usize) -> bool {
    let rect = gallery::captured_card_rect(egui::Pos2::ZERO, 1.0, index, false);
    [rect.left(), rect.top()] == [card.x, card.y]
}

impl RenderOnly {
    /// Only diagnostic PNGs. The report cannot satisfy the independent-review gate.
    pub fn write_tb15_batch(&self, out: &Path, root: &Path, evidence: &Path) -> Result<(), Box<dyn Error>> {
        if out.exists() {
            return Err("TB1.5 batch requires a fresh output directory".into());
        }
        let bundle = strict_bundle(evidence)?;
        let fixtures = FixtureSet::read_pinned(root, Some(FIXTURE_SHA))?;
        let root = root.canonicalize()?;
        let mut images = Vec::new();
        let mut rows = Vec::new();
        for (i, row) in bundle.scenes.into_iter().enumerate() {
            let (name, page, active, expected) = ROWS[i];
            if row.ordinal as usize != i + 8 || row.scene != format!("tb1d1.library.{name}")
                || row.page_state != page || row.locale != "zh-CN"
                || row.viewport_css != [1353, 761] || row.resolution != [1920, 1080]
                || row.dpr != 1.42 || row.scroll_xy != [0.0, 0.0]
                || row.front_cards.len() > 12
            {
                return Err("TB1.5 batch scene, order, or viewport mismatch".into());
            }
            let mut item = serde_json::json!({
                "ordinal": row.ordinal, "scene": row.scene,
                "reference_png_sha256": row.png_sha256,
                "reference_layout_sha256": row.layout_sha256,
                "independent_same_state": false, "pixel_gate": "NOT_RUN",
            });
            if let Some(active) = active {
                let mut slots = [None; 12];
                let mut textures = Vec::new();
                let mut appids = Vec::new();
                let mut paints = Vec::new();
                for (index, card) in row.front_cards.iter().enumerate() {
                    let id = card.appid.filter(|id| *id != 0).ok_or("unknown grid AppID")?;
                    if !geometry_matches(card, index) || appids.contains(&id) {
                        return Err("TB1.5 grid order or ownership mismatch".into());
                    }
                    appids.push(id);
                    match card.status.as_str() {
                        "STAGED_SAME_APPID_SLOT_BYTES" => {
                            let name = card.fixture_path.as_deref().ok_or("missing staged capsule path")?;
                            let sum = card.fixture_sha256.as_deref().ok_or("missing staged capsule SHA-256")?;
                            let bytes = card.fixture_bytes.ok_or("missing staged capsule byte count")?;
                            let slot = card.required_slot.as_deref().ok_or("missing staged capsule slot")?;
                            let texture = crate::fixture::read_pinned_capsule(&root, id, slot, name, bytes, sum)?;
                            slots[index] = Some(textures.len());
                            textures.push(texture);
                        }
                        "HOLD_MISSING_EXACT_SLOT" => (),
                        _ => return Err("unrecognized TB1.5 grid evidence".into()),
                    }
                    paints.push(serde_json::json!({
                        "appid": id, "cell": index, "painted": slots[index].is_some(),
                        "required_slot": card.required_slot.as_deref(),
                        "capsule_sha256": if slots[index].is_some() { card.fixture_sha256.as_deref() } else { None },
                    }));
                }
                if textures.len() != expected {
                    return Err("TB1.5 staged card count changed".into());
                }
                let frame = self.capture_inner(
                    Scene::LibraryChrome,
                    Some(&fixtures.fonts),
                    &textures,
                    crate::fixture::FixturePresentation {
                        tb15_projection: Some(Projection { active, slots }),
                        ..Default::default()
                    },
                )?;
                let mut bytes = Vec::new();
                frame.write_png(&mut bytes)?;
                let name = format!("{:02}-{page}.projection.png", row.ordinal);
                item["status"] = "PROJECTION_ONLY".into();
                item["semantic_focus"] = serde_json::Value::Null;
                item["painted_cards"] = textures.len().into();
                item["cards"] = paints.into();
                item["png_sha256"] = sha(&bytes).into();
                item["png"] = name.clone().into();
                images.push((name, bytes));
            } else {
                item["status"] = match row.ordinal {
                    8 => "HOLD_DOWNLOADS_STATE",
                    10 => "HOLD_COLLECTIONS_STATE",
                    14 => "HOLD_UNIDENTIFIED_NON_STEAM_ART",
                    _ => return Err("invalid TB1.5 HOLD scene".into()),
                }.into();
            }
            rows.push(item);
        }
        // No output until every evidence/texture and renderer call is complete.
        // No legacy output can be overwritten; independent review must be external.
        fs::create_dir(out)?;
        for (name, bytes) in images {
            OpenOptions::new().create_new(true).write(true).open(out.join(name))?.write_all(&bytes)?;
        }
        let report = serde_json::json!({
            "schema": "aurora-tb15-shared-projection-v1", "source_evidence_sha256": SCENES_SHA,
            "fixture_manifest_sha256": FIXTURE_SHA, "reference_pixels_used": false,
            "product_pass": false, "real_device": false, "rows": rows,
        });
        let file = OpenOptions::new().create_new(true).write(true).open(out.join("projection-report.json"))?;
        serde_json::to_writer_pretty(file, &report)?;
        println!("TB-1.5 ordinals 08-14: 4 diagnostic projections, 3 HOLD; 0 same-state comparisons");
        Ok(())
    }
}

impl Projection {
    pub(crate) fn paint(self, p: &Painter, screen: Rect, canvas: CaptureCanvas, lang: Lang, textures: &[FixtureTexture]) {
        use gallery::RecentRailCategory as C;
        let unit = snapshot_scale(canvas);
        gallery::paint_recent_backplate(p, screen, unit, true);
        // This archive labels its legacy GreatOnDeck route as SteamOS Compatible.
        // Selection is observed; focus and counts are not independently bound.
        let cats = [C::SteamOsCompatible, C::AllGames, C::Installed, C::Favorites,
            C::Collections, C::NonSteam, C::Soundtracks];
        let labels = ["\u{517c}\u{5bb9} SteamOS", "\u{6240}\u{6709}\u{6e38}\u{620f}",
            "\u{5df2}\u{5b89}\u{88c5}", "\u{6536}\u{85cf}", "\u{5408}\u{96c6}",
            "\u{975e} Steam", "\u{539f}\u{58f0}\u{8f68}"];
        let tabs = std::array::from_fn(|i| gallery::RailTab {
            category: cats[i], label: labels[i], count: None,
        });
        gallery::paint_recent_rail(p, screen.min, unit, tabs, self.active, GlyphFamily::Keyboard,
            [SteamGlyph::KeyCap("F6"), SteamGlyph::KeyCap("F7")], |_, _| false);
        gallery::paint_recent_heading(p, screen.min, unit, tr_for_language(lang, "Recent"));
        for (index, slot) in self.slots.into_iter().enumerate() {
            let Some(slot) = slot else { continue };
            let rect = gallery::captured_card_rect(screen.min, unit, index, false);
            paint_tb15_resting_card(p, rect, canvas, crate::fixture::id(slot), textures[slot].size());
        }
    }
}
