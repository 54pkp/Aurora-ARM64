//! Read only viewport metadata, never reference pixels, assets, or page content.

use serde::Deserialize;
use std::{error::Error, fs::File, io::Read, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct CaptureViewport {
    width: u32,
    height: u32,
    dpr: f32,
}

impl CaptureViewport {
    /// Backward-compatible fixture profile from the four 1080p Odin layout
    /// sidecars. These are recorded inputs, not a resolution-to-scale rule.
    pub const ODIN_1080P: Self = Self {
        width: 1353,
        height: 761,
        dpr: 1.42,
    };

    /// Verify the four known same-display captures before rendering. Read
    /// only viewport/locale metadata: nodes and images never provide textures.
    pub fn read_odin_layout_set(root: &Path) -> Result<Self, Box<dyn Error>> {
        const FILES: [&str; 4] = [
            "home.topbar.default.layout.json",
            "library.grid.default.layout.json",
            "library.detail.default.layout.json",
            "settings.internet.default.layout.json",
        ];
        let root = root.canonicalize()?;
        let mut measured = None;
        for name in FILES {
            let path = root.join(name).canonicalize()?;
            if path.parent() != Some(root.as_path()) {
                return Err("layout sidecar must stay inside the reference directory".into());
            }
            let viewport = Self::read_sidecar(&path)?;
            if measured.is_some_and(|expected| expected != viewport) {
                return Err(
                    "Home, Library, Detail and Settings disagree about viewport or DPR".into(),
                );
            }
            measured = Some(viewport);
        }
        measured.ok_or_else(|| "no measured viewport".into())
    }

    fn read_sidecar(path: &Path) -> Result<Self, Box<dyn Error>> {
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
        Ok(Self::from_sidecar(&bytes)?)
    }

    pub(crate) fn from_sidecar(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        #[derive(Deserialize)]
        struct Layout {
            viewport: CaptureViewport,
            lang: String,
        }
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let layout = serde_json::from_slice::<Layout>(bytes)?;
        let Self { width, height, dpr } = layout.viewport;
        if !layout.lang.eq_ignore_ascii_case("zh-cn") {
            return Err("expected a Simplified Chinese capture layout".into());
        }
        if !(0.5..=4.0).contains(&dpr)
            || (width as f32 - crate::WIDTH as f32 / dpr).abs() > 1.0
            || (height as f32 - crate::HEIGHT as f32 / dpr).abs() > 1.0
        {
            return Err("viewport and DPR do not match the 1920x1080 frame".into());
        }
        Ok(Self { width, height, dpr })
    }

    pub fn dpr(self) -> f32 {
        self.dpr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
