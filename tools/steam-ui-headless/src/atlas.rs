use egui::{
    Color32, Pos2, TextureId,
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
        // Clamp-to-edge bilinear sampling of premultiplied atlas colors. Pixel
        // centers are half a texel in from the texture bounds.
        let [w, h] = self.size;
        let x = (f64::from(uv.x) * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
        let y = (f64::from(uv.y) * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let dx = x - x0 as f64;
        let dy = y - y0 as f64;
        let [a, b, c, d] = [y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1]
            .map(|i| self.pixels[i].to_array().map(f64::from));
        std::array::from_fn(|i| {
            (a[i] * (1.0 - dx) + b[i] * dx) * (1.0 - dy) + (c[i] * (1.0 - dx) + d[i] * dx) * dy
        })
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
    use egui::{ColorImage, TextureOptions, epaint::ImageDelta};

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
