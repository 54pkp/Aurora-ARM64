use egui::{
    Color32, Pos2, TextureId, TextureOptions,
    epaint::{ImageData, textures::TexturesDelta},
};

/// Premultiplied gamma-space texels for a single offline texture.
pub(crate) struct TexturePixels {
    pub(crate) size: [usize; 2],
    pub(crate) pixels: Vec<Color32>,
}

impl TexturePixels {
    /// Decode the fresh Context's only managed texture (the font atlas).
    pub(crate) fn from_delta(delta: &mut TexturesDelta) -> Result<Self, &'static str> {
        let result = Self::decode_delta(delta);
        // All commands are either applied to our private atlas or explicitly
        // rejected. The vendored epaint detects silently dropped commands.
        delta.clear();
        result
    }

    fn decode_delta(delta: &TexturesDelta) -> Result<Self, &'static str> {
        let id = TextureId::Managed(0);
        if delta.set.len() != 1 || !delta.free.is_empty() {
            return Err("unexpected texture changes in the single-frame fixture");
        }
        let mut atlas: Option<Self> = None;
        for patch in delta.set.get(&id).ok_or("missing fixture font atlas")? {
            // The offline sampler is bilinear, clamped to the edge, and has
            // no mipmaps. Reject other options rather than rendering silently
            // with a different sampler than the requested one.
            if patch.options != TextureOptions::LINEAR {
                return Err("fixture font atlas requires linear clamp-to-edge sampling without mipmaps");
            }
            let ImageData::Color(image) = &patch.image;
            let [w, h] = image.size;
            if w == 0 || h == 0 || w > 4096 || h > 4096 || w * h != image.pixels.len() {
                return Err("invalid fixture font atlas dimensions");
            }
            if let Some([x, y]) = patch.pos {
                let full = atlas.as_mut().ok_or("partial atlas before full upload")?;
                let [stride, rows] = full.size;
                if x > stride || y > rows || w > stride - x || h > rows - y {
                    return Err("fixture atlas patch out of bounds");
                }
                for (row, src) in image.pixels.chunks_exact(w).enumerate() {
                    let start = (y + row) * stride + x;
                    full.pixels[start..start + w].copy_from_slice(src);
                }
            } else {
                atlas = Some(Self {
                    size: image.size,
                    pixels: image.pixels.clone(),
                });
            }
        }
        let atlas = atlas.ok_or("empty fixture font atlas")?;
        if atlas.pixels[0] != Color32::WHITE {
            return Err("expected a white atlas origin");
        }
        Ok(atlas)
    }

    pub(crate) fn sample(&self, uv: Pos2) -> [f64; 4] {
        crate::home_scene_paint::sample_color_pixels(self.size, &self.pixels, uv)
    }

    #[cfg(test)]
    pub(crate) fn white() -> Self {
        Self {
            size: [1, 1],
            pixels: vec![Color32::WHITE],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{ColorImage, TextureFilter, epaint::ImageDelta};

    #[test]
    fn atlas_rejects_incompatible_sampler_on_full_upload_or_patch() {
        let id = TextureId::Managed(0);
        let full = || ColorImage::filled([2, 1], Color32::WHITE);
        for options in [
            TextureOptions::NEAREST,
            TextureOptions::LINEAR_REPEAT,
            TextureOptions::LINEAR.with_mipmap_mode(Some(TextureFilter::Linear)),
        ] {
            for is_partial in [false, true] {
                let mut delta = TexturesDelta::default();
                if is_partial {
                    delta.push(id, ImageDelta::full(full(), TextureOptions::LINEAR));
                    delta.push(
                        id,
                        ImageDelta::partial(
                            [1, 0],
                            ColorImage::filled([1, 1], Color32::TRANSPARENT),
                            options,
                        ),
                    );
                } else {
                    delta.push(id, ImageDelta::full(full(), options));
                }
                assert!(matches!(
                    TexturePixels::from_delta(&mut delta),
                    Err("fixture font atlas requires linear clamp-to-edge sampling without mipmaps")
                ));
                assert!(delta.is_empty());

                // A later, valid frame still uses the usual linear sampler.
                delta.push(id, ImageDelta::full(full(), TextureOptions::LINEAR));
                let atlas = TexturePixels::from_delta(&mut delta).unwrap();
                assert_eq!(atlas.sample(Pos2::ZERO), [255.0; 4]);
                assert!(delta.is_empty());
            }
        }
    }

    #[test]
    fn atlas_accepts_bounded_patches_and_interpolates_coverage() {
        let id = TextureId::Managed(0);
        let mut delta = TexturesDelta::default();
        delta.push(
            id,
            ImageDelta::full(
                ColorImage::filled([2, 1], Color32::WHITE),
                TextureOptions::LINEAR,
            ),
        );
        delta.push(
            id,
            ImageDelta::partial(
                [1, 0],
                ColorImage::filled([1, 1], Color32::TRANSPARENT),
                TextureOptions::LINEAR,
            ),
        );
        let atlas = TexturePixels::from_delta(&mut delta).unwrap();
        assert_eq!(atlas.sample(Pos2::ZERO), [255.0; 4]);
        assert_eq!(atlas.sample(egui::pos2(0.5, 0.5)), [127.5; 4]);
        assert!(delta.is_empty());
        delta.push(
            id,
            ImageDelta::full(
                ColorImage::filled([2, 1], Color32::WHITE),
                TextureOptions::LINEAR,
            ),
        );
        delta.push(
            id,
            ImageDelta::partial(
                [2, 0],
                ColorImage::filled([1, 1], Color32::WHITE),
                TextureOptions::LINEAR,
            ),
        );
        assert!(TexturePixels::from_delta(&mut delta).is_err());
    }
}
