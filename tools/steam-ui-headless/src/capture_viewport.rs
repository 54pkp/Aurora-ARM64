//! Read only viewport and allowlisted Settings geometry metadata, never reference pixels or content.

use crate::scene::settings_capture::SettingsCapture;
use serde::Deserialize;
use std::{error::Error, fs::File, io::Read, path::Path};

const LAYOUT_FILES: [&str; 4] = [
    "home.topbar.default.layout.json",
    "library.grid.default.layout.json",
    "library.detail.default.layout.json",
    "settings.internet.default.layout.json",
];

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CaptureViewport {
    width: u32,
    height: u32,
    dpr: f32,
    #[serde(skip)]
    pub(crate) settings: Option<SettingsCapture>,
    #[serde(skip)]
    pub(crate) detail_uncovered_header: bool,
    #[serde(skip)]
    pub(crate) display_color_entry:
        Option<crate::scene::display_color_capture::DisplayColorCapture>,
    #[serde(skip)]
    pub(crate) internet_peer: Option<crate::scene::settings_capture::peer::PeerCapture>,
}

impl CaptureViewport {
    /// Backward-compatible fixture profile from the four 1080p Odin layout
    /// sidecars. These are recorded inputs, not a resolution-to-scale rule.
    pub const ODIN_1080P: Self = Self {
        width: 1353,
        height: 761,
        dpr: 1.42,
        settings: None,
        detail_uncovered_header: false,
        display_color_entry: None,
        internet_peer: None,
    };

    /// Verify the four known same-display captures before rendering. Read
    /// viewport/locale and Settings structural bounds only, never textures.
    pub fn read_odin_layout_set(root: &Path) -> Result<Self, Box<dyn Error>> {
        let root = root.canonicalize()?;
        let mut measured = None;
        let mut settings = None;
        let mut detail_uncovered_header = false;
        for name in LAYOUT_FILES {
            let path = root.join(name).canonicalize()?;
            if path.parent() != Some(root.as_path()) {
                return Err("layout sidecar must stay inside the reference directory".into());
            }
            let bytes = Self::read_sidecar(&path)?;
            let viewport = Self::from_sidecar(&bytes)?;
            if measured
                .as_ref()
                .is_some_and(|expected| expected != &viewport)
            {
                return Err(
                    "Home, Library, Detail and Settings disagree about viewport or DPR".into(),
                );
            }
            if name == "library.detail.default.layout.json" {
                detail_uncovered_header = Self::detail_uncovered_header(&bytes);
            }
            if name == "settings.internet.default.layout.json" {
                settings =
                    SettingsCapture::parse(&bytes, viewport.width as f32, viewport.height as f32);
                if settings.is_none() {
                    return Err("expected matched Settings Internet layout geometry".into());
                }
            }
            measured = Some(viewport);
        }
        let mut viewport = measured.ok_or("no measured viewport")?;
        viewport.settings = settings;
        viewport.detail_uncovered_header = detail_uncovered_header;
        Ok(viewport)
    }

    // Only the recorded default detail sidecar may supply this state.
    // The separately bound fixture still has to be InstalledActivity.
    fn detail_uncovered_header(bytes: &[u8]) -> bool {
        use sha2::{Digest, Sha256};
        // This exact reviewed layout records scroll=(0,0), Play focus,
        // transparent global header and a 75pt black .5-to-clear hero veil.
        // Alternate/unknown layouts keep the conservative fallback opacity.
        format!("{:x}", Sha256::digest(bytes))
            == "538ae1c19bec7d3632163b1cb8cd9a717772cfcd175a93ede6de61a4b0a8fe9c"
    }

    /// Narrow separately measured Display parent color entry; not a
    /// /colorsettings child or one of the frozen batch fixtures.
    pub fn read_display_color_entry(root: &Path, state: &Path) -> Result<Self, Box<dyn Error>> {
        let root = root.canonicalize()?;
        let layout = root
            .join("settings.display.default.layout.json")
            .canonicalize()?;
        if layout.parent() != Some(root.as_path()) {
            return Err("Display layout must remain in the reference root".into());
        }
        let bytes = Self::read_sidecar(&layout)?;
        let mut viewport = Self::from_sidecar(&bytes)?;
        viewport.display_color_entry = Some(
            crate::scene::display_color_capture::DisplayColorCapture::read_state(
                &bytes,
                state,
                viewport.width,
                viewport.height,
                viewport.dpr,
            )?,
        );
        Ok(viewport)
    }

    /// Independent narrow scrolled peer capture, not the frozen default.
    pub fn read_internet_peer(root: &Path, state: &Path) -> Result<Self, Box<dyn Error>> {
        let root = root.canonicalize()?;
        let layout = root.join("settings.internet.scrolled1.layout.json").canonicalize()?;
        if layout.parent() != Some(root.as_path()) {
            return Err("Internet peer layout must remain inside the reference root".into());
        }
        let bytes = Self::read_sidecar(&layout)?;
        let mut viewport = Self::from_sidecar(&bytes)?;
        viewport.internet_peer = Some(crate::scene::settings_capture::peer::PeerCapture::read_state(
            &bytes, state, viewport.width, viewport.height, viewport.dpr,
        )?);
        Ok(viewport)
    }

    fn read_sidecar(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
        const MAX_SIDECAR: u64 = 2 * 1024 * 1024;
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".layout.json"))
        {
            return Err("expected an explicit .layout.json viewport sidecar".into());
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_SIDECAR {
            return Err("expected a regular layout sidecar no larger than 2 MiB".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_SIDECAR + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_SIDECAR {
            return Err("layout sidecar exceeds 2 MiB".into());
        }
        if bytes.starts_with(b"\xef\xbb\xbf") {
            bytes.drain(..3);
        }
        Ok(bytes)
    }

    pub(crate) fn from_sidecar(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        #[derive(Deserialize)]
        struct Layout {
            viewport: CaptureViewport,
            lang: String,
        }
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let layout = serde_json::from_slice::<Layout>(bytes)?;
        let Self {
            width, height, dpr, ..
        } = layout.viewport;
        if !layout.lang.eq_ignore_ascii_case("zh-cn") {
            return Err("expected a Simplified Chinese capture layout".into());
        }
        if !(0.5..=4.0).contains(&dpr)
            || (width as f32 - crate::WIDTH as f32 / dpr).abs() > 1.0
            || (height as f32 - crate::HEIGHT as f32 / dpr).abs() > 1.0
        {
            return Err("viewport and DPR do not match the 1920x1080 frame".into());
        }
        Ok(layout.viewport)
    }

    /// Optional, explicitly selected anonymous observation document. The
    /// state loader is independent of reference-layout byte serialization.
    pub fn with_settings_state(mut self, path: &Path) -> Result<Self, Box<dyn Error>> {
        const MAX_STATE: u64 = 16 * 1024;
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".settings-state.json"))
        {
            return Err("expected an explicit .settings-state.json observation file".into());
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_STATE {
            return Err("expected a regular bounded Settings state document".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE {
            return Err("Settings state document exceeds 16 KiB".into());
        }
        self.settings
            .as_mut()
            .ok_or("Settings state requires measured layout evidence")?
            .bind_state(&bytes, self.width, self.height, self.dpr)?;
        Ok(self)
    }

    pub fn dpr(&self) -> f32 {
        self.dpr
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct SyntheticLayoutSet(PathBuf);

    impl SyntheticLayoutSet {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "aurora-headless-layout-set-{}-{stamp}-{sequence}",
                std::process::id(),
            ));
            fs::create_dir(&root).unwrap();
            let this = Self(root);
            let viewport = json!({"width":1536,"height":864,"dpr":1.25});
            for name in LAYOUT_FILES {
                let document = if name == LAYOUT_FILES[3] {
                    json!({
                        "lang": "zh-CN", "viewport": viewport.clone(),
                        "nodes": crate::scene::settings_capture::synthetic_nodes_for_tests(),
                    })
                } else {
                    json!({"lang":"zh-CN","viewport":viewport.clone()})
                };
                this.write(name, &document);
            }
            this
        }

        fn write(&self, name: &str, document: &serde_json::Value) {
            assert!(LAYOUT_FILES.contains(&name));
            fs::write(self.0.join(name), serde_json::to_vec(document).unwrap()).unwrap();
        }
    }

    const TEST_STATE_FILE: &str = "synthetic.settings-state.json";

    impl Drop for SyntheticLayoutSet {
        fn drop(&mut self) {
            for name in LAYOUT_FILES {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_file(self.0.join(TEST_STATE_FILE));
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn explicit_state_file_changes_visual_model_not_layout_serialization() {
        let files = SyntheticLayoutSet::new();
        let state_path = files.0.join(TEST_STATE_FILE);
        let doc = crate::scene::settings_capture::synthetic_state_for_tests();
        fs::write(&state_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let plain = CaptureViewport::read_odin_layout_set(&files.0).unwrap();
        let selected = plain.clone().with_settings_state(&state_path).unwrap();
        assert_ne!(plain, selected);
        let layout = fs::read(files.0.join(LAYOUT_FILES[3])).unwrap();
        let equivalent = serde_json::from_slice::<serde_json::Value>(&layout).unwrap();
        fs::write(
            files.0.join(LAYOUT_FILES[3]),
            serde_json::to_vec_pretty(&equivalent).unwrap(),
        )
        .unwrap();
        let selected_equivalent = CaptureViewport::read_odin_layout_set(&files.0)
            .unwrap()
            .with_settings_state(&state_path)
            .unwrap();
        assert_eq!(selected, selected_equivalent);
        assert!(
            CaptureViewport::ODIN_1080P
                .with_settings_state(&state_path)
                .is_err()
        );
    }

    #[test]
    fn actual_layout_set_entry_projects_body_and_withholds_fake_status() {
        use egui::{RawInput, Shape, ViewportId};
        use i18n::{Lang, tr_for_language};

        let input_files = SyntheticLayoutSet::new();
        let viewport = CaptureViewport::read_odin_layout_set(&input_files.0).unwrap();
        assert_eq!(viewport.dpr(), 1.25);
        let settings = viewport.settings.as_ref().unwrap();
        let canvas = crate::CaptureCanvas::with_viewport(true, &viewport);
        let screen = canvas.screen();
        assert_eq!((screen.width(), screen.height()), (1536.0, 864.0));
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::scene::fixture_fonts(true, None));
        let mut input = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(canvas.dpr);
        let lang = Lang::SimplifiedChinese;
        let mut out = ctx.run_ui(input, |ui| {
            crate::Scene::SettingsChrome.paint(
                ui.painter(),
                screen,
                canvas,
                lang,
                &[],
                Default::default(),
                Some(settings),
            );
        });
        crate::test_textures::FrameTextures::default().finish(&mut out);
        assert_eq!(out.pixels_per_point, 1.25);
        let labels: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        let hidden = tr_for_language(lang, "Network (name hidden)|capture-settings");
        let unknown = tr_for_language(lang, "State unverified|capture-settings");
        assert_eq!(labels.iter().filter(|&&s| s == hidden).count(), 2);
        assert!(labels.contains(&unknown));
        assert!(!labels.contains(&tr_for_language(lang, "Settings")));
        assert!(!labels.contains(&"82%"));
        assert!(!labels.contains(&"10:09"));
        assert!(!labels.contains(&"A"));
    }

    #[test]
    fn fixture_render_entry_rejects_empty_body_and_accepts_measured_layout() {
        use std::ffi::OsStr;
        // Local checked-in smoke font, no real fixture/account art or system access.
        let fixture = crate::FixtureSet {
            art: Vec::new(),
            fonts: crate::fixture::FixtureFonts {
                regular: egui::FontData::from_static(include_bytes!(
                    "../../../apps/desktop/src/bigpicture/steam_ui/sort_font_w52/DroidSansFallback-W52.ttf"
                )).into(),
                bold: None,
            },
            presentation: Default::default(),
            missing_sources: Vec::new(),
        };
        let gate = crate::RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let error = gate
            .capture_with_fixture(crate::Scene::SettingsChrome, &fixture)
            .err()
            .unwrap();
        assert!(error.contains("AURORA_HEADLESS_CAPTURE_LAYOUT_DIR"));
        assert_eq!(
            gate.capture_with_measured_fixture(
                crate::Scene::SettingsChrome,
                &fixture,
                CaptureViewport::ODIN_1080P,
            )
            .err(),
            Some(error),
        );

        let files = SyntheticLayoutSet::new();
        let measured = CaptureViewport::read_odin_layout_set(&files.0).unwrap();
        assert!(gate.validate_fixture_request(None, Some(&measured)).is_ok());
        assert!(
            gate.validate_fixture_request(Some(crate::Scene::SettingsChrome), Some(&measured))
                .is_ok()
        );
        let frame = gate
            .capture_with_measured_fixture(crate::Scene::SettingsChrome, &fixture, measured)
            .unwrap();
        let pixel = |x: usize, y: usize| {
            &frame.rgba[(y * crate::WIDTH + x) * 4..(y * crate::WIDTH + x) * 4 + 4]
        };
        // Compare independently selected blank regions inside the body, not
        // the chrome: both panes must be painted at the alternate real DPR.
        // The independently laid-out pane materials also continue under
        // the transparent global header, with no fabricated duplicate title.
        assert_eq!(
            pixel(5, 20),
            crate::steam_skin::SpPalette::PROPERTIES_NAV_BG
                .to_array()
                .as_slice()
        );
        assert_eq!(
            pixel(1915, 20),
            crate::steam_skin::SpPalette::PROPERTIES_CONTENT_BG
                .to_array()
                .as_slice()
        );
        assert_eq!(
            pixel(5, 500),
            crate::steam_skin::SpPalette::PROPERTIES_NAV_BG
                .to_array()
                .as_slice()
        );
        assert_eq!(
            pixel(1915, 500),
            crate::steam_skin::SpPalette::PROPERTIES_CONTENT_BG
                .to_array()
                .as_slice()
        );
    }

    #[test]
    fn actual_layout_set_entry_rejects_dpr_locale_and_incomplete_internet_evidence() {
        let files = SyntheticLayoutSet::new();
        let ordinary = json!({"lang":"zh-CN","viewport":{"width":1536,"height":864,"dpr":1.25}});
        // A geometrically valid but different measured viewport must not be mixed in.
        files.write(
            LAYOUT_FILES[1],
            &json!({
                "lang":"zh-CN","viewport":{"width":1353,"height":761,"dpr":1.42},
            }),
        );
        assert!(CaptureViewport::read_odin_layout_set(&files.0).is_err());
        files.write(LAYOUT_FILES[1], &ordinary);

        files.write(
            LAYOUT_FILES[2],
            &json!({
                "lang":"en-US","viewport":{"width":1536,"height":864,"dpr":1.25},
            }),
        );
        assert!(CaptureViewport::read_odin_layout_set(&files.0).is_err());
        files.write(LAYOUT_FILES[2], &ordinary);

        // Matching metadata alone is insufficient for a content projection.
        files.write(LAYOUT_FILES[3], &ordinary);
        assert!(CaptureViewport::read_odin_layout_set(&files.0).is_err());
    }

    #[test]
    fn measured_dpr_must_match_both_axes_and_is_not_forced_to_the_odin_default() {
        let sample = br#"{"lang":"zh-cn","viewport":{"width":1353,"height":761,"dpr":1.4199999570846558},"nodes":[{"unused":["not a texture"]}]}"#;
        assert_eq!(
            CaptureViewport::from_sidecar(sample).unwrap(),
            CaptureViewport::ODIN_1080P,
        );
        let other = br#"{"lang":"zh-cn","viewport":{"width":1536,"height":864,"dpr":1.25}}"#;
        assert_eq!(CaptureViewport::from_sidecar(other).unwrap().dpr(), 1.25);
        for invalid in [
            &br#"{"lang":"zh-cn","viewport":{"width":1536,"height":860,"dpr":1.25}}"#[..],
            &br#"{"lang":"zh-cn","viewport":{"width":1533,"height":864,"dpr":1.25}}"#[..],
            &br#"{"lang":"en-US","viewport":{"width":1536,"height":864,"dpr":1.25}}"#[..],
            &br#"{"lang":"zh-cn","viewport":{"width":0,"height":864,"dpr":1.25}}"#[..],
            &br#"{"lang":"zh-cn","viewport":{"width":1920,"height":1080,"dpr":0}}"#[..],
            &br#"{"lang":"zh-cn","viewport":{"width":1353,"height":761}}"#[..],
        ] {
            assert!(CaptureViewport::from_sidecar(invalid).is_err());
        }
    }
}
