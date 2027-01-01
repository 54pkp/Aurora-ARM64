//! NV12 (what the H.264 decoder outputs) to RGBA for egui textures.

use egui::Color32;

/// Convert an NV12 picture (limited range) to opaque RGBA pixels.
/// `stride` is the byte pitch of both planes, `uv` starts the chroma plane.
/// BT.709 for HD, BT.601 for SD, like players do when the stream says nothing.
/// Invalid plane geometry at a supported size produces an opaque black picture.
pub fn nv12_to_rgba(y: &[u8], uv: &[u8], stride: usize, width: usize, height: usize, out: &mut Vec<Color32>) {
    let max_dim = crate::mp4::MAX_DIM as usize;
    if width == 0 || height == 0 || width > max_dim || height > max_dim {
        out.clear();
        return;
    }
    let total = width * height;
    let uv_bytes = width.div_ceil(2) * 2;
    let plane_fits = |plane: &[u8], rows: usize, row_bytes: usize| {
        row_bytes <= stride
            && (rows - 1)
                .checked_mul(stride)
                .and_then(|offset| offset.checked_add(row_bytes))
                .is_some_and(|end| end <= plane.len())
    };
    out.resize(total, Color32::BLACK);
    // A short plane cannot be converted safely. Keep the same dimensions for
    // ColorImage, without showing pixels from a previously reused buffer.
    if !plane_fits(y, height, width) || !plane_fits(uv, height.div_ceil(2), uv_bytes) {
        out.fill(Color32::BLACK);
        return;
    }
    // Fixed-point coefficients (<< 13).
    let (rv, gu, gv, bu) = if height >= 600 { (14686, 1747, 4366, 17305) } else { (13074, 3203, 6660, 16531) };
    const YS: i32 = 9539; // 255/219 << 13
    #[inline(always)]
    fn clamp_u8(v: i32) -> u8 {
        (v >> 13).clamp(0, 255) as u8
    }
    #[inline(always)]
    fn pixel(yy: u8, r_off: i32, g_off: i32, b_off: i32) -> Color32 {
        let l = (yy as i32 - 16) * YS;
        Color32::from_rgb(clamp_u8(l + r_off), clamp_u8(l + g_off), clamp_u8(l + b_off))
    }

    let pairs = width / 2;
    let has_odd = (width & 1) != 0;

    // Process 2 luma rows per chroma row so UV loads and chroma offsets are computed once per 2x2 block.
    let mut row = 0;
    while row + 1 < height {
        let y0 = &y[row * stride..row * stride + width];
        let y1 = &y[(row + 1) * stride..(row + 1) * stride + width];
        let crow = &uv[(row / 2) * stride..(row / 2) * stride + uv_bytes];
        let (o0, o1) = out[row * width..(row + 2) * width].split_at_mut(width);
        let c_pairs = &crow[..pairs * 2];
        for (i, c) in c_pairs.chunks_exact(2).enumerate() {
            let x = i * 2;
            let u = c[0] as i32 - 128;
            let v = c[1] as i32 - 128;
            let r_off = rv * v;
            let g_off = -gu * u - gv * v;
            let b_off = bu * u;
            o0[x] = pixel(y0[x], r_off, g_off, b_off);
            o0[x + 1] = pixel(y0[x + 1], r_off, g_off, b_off);
            o1[x] = pixel(y1[x], r_off, g_off, b_off);
            o1[x + 1] = pixel(y1[x + 1], r_off, g_off, b_off);
        }
        if has_odd {
            let x = pairs * 2;
            let u = crow[x] as i32 - 128;
            let v = crow[x + 1] as i32 - 128;
            let r_off = rv * v;
            let g_off = -gu * u - gv * v;
            let b_off = bu * u;
            o0[x] = pixel(y0[x], r_off, g_off, b_off);
            o1[x] = pixel(y1[x], r_off, g_off, b_off);
        }
        row += 2;
    }
    if row < height {
        let y0 = &y[row * stride..row * stride + width];
        let crow = &uv[(row / 2) * stride..(row / 2) * stride + uv_bytes];
        let o0 = &mut out[row * width..(row + 1) * width];
        for (i, c) in crow[..pairs * 2].chunks_exact(2).enumerate() {
            let x = i * 2;
            let u = c[0] as i32 - 128;
            let v = c[1] as i32 - 128;
            let r_off = rv * v;
            let g_off = -gu * u - gv * v;
            let b_off = bu * u;
            o0[x] = pixel(y0[x], r_off, g_off, b_off);
            o0[x + 1] = pixel(y0[x + 1], r_off, g_off, b_off);
        }
        if has_odd {
            let x = pairs * 2;
            let u = crow[x] as i32 - 128;
            let v = crow[x + 1] as i32 - 128;
            let r_off = rv * v;
            let g_off = -gu * u - gv * v;
            let b_off = bu * u;
            o0[x] = pixel(y0[x], r_off, g_off, b_off);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn grey_and_white() {
        let y = [16u8, 235, 126, 126];
        let uv = [128u8, 128];
        let mut out = Vec::new();
        super::nv12_to_rgba(&y, &uv, 2, 2, 2, &mut out);
        assert_eq!(out[0], egui::Color32::BLACK);
        assert_eq!(out[1], egui::Color32::WHITE);
        assert!((out[2].r() as i32 - 128).abs() <= 1);
    }

    #[test]
    fn odd_visible_frame_ignores_pitch_and_allocation_padding() {
        // Visible 3x3 inside a picture with a 6-byte pitch and a padded fourth
        // luma row. The last chroma row omits trailing padding, but not data.
        let stride = 6;
        let y = [
            16, 235, 100, 199, 198, 197,
            235, 16, 110, 196, 195, 194,
            126, 125, 120, 193, 192, 191,
            12, 13, 14, 15, 16, 17,
        ];
        let uv = [128, 128, 90, 180, 35, 245, 150, 110, 240, 64];
        let mut out = vec![egui::Color32::LIGHT_GREEN; 11];
        super::nv12_to_rgba(&y, &uv, stride, 3, 3, &mut out);
        assert_eq!(out.len(), 9);
        let expected = [
            (16, 128, 128), (235, 128, 128), (100, 90, 180),
            (235, 128, 128), (16, 128, 128), (110, 90, 180),
            (126, 150, 110), (125, 150, 110), (120, 240, 64),
        ];
        for (index, (y, u, v)) in expected.into_iter().enumerate() {
            assert_color(out[index], reference(y, u, v, false));
        }
    }

    #[test]
    fn odd_pitch_does_not_borrow_uv_bytes_from_the_next_row() {
        let mut out = vec![egui::Color32::LIGHT_GREEN; 9];
        super::nv12_to_rgba(&[200; 9], &[128; 7], 3, 3, 3, &mut out);
        assert_eq!(out, vec![egui::Color32::BLACK; 9]);
        // Exactly the buffer size accepted by the frame producer: no spare
        // byte at the tail. Conversion still must not panic.
        out.fill(egui::Color32::LIGHT_GREEN);
        super::nv12_to_rgba(&[200; 9], &[128; 6], 3, 3, 3, &mut out);
        assert_eq!(out, vec![egui::Color32::BLACK; 9]);
    }

    #[test]
    fn truncated_or_overflowing_plane_clears_reused_pixels() {
        for (y, uv, stride) in [
            (&[200; 10][..], &[128; 8][..], 4),
            (&[200; 11][..], &[128; 7][..], 4),
            (&[200; 11][..], &[128; 8][..], usize::MAX),
        ] {
            let mut out = vec![egui::Color32::LIGHT_GREEN; 9];
            super::nv12_to_rgba(y, uv, stride, 3, 3, &mut out);
            assert_eq!(out, vec![egui::Color32::BLACK; 9]);
        }
    }

    #[test]
    fn limited_range_fallback_preserves_black_white_and_sd_hd_matrix() {
        for height in [599usize, 600] {
            let mut y = vec![100; height * 4];
            y[..4].copy_from_slice(&[0, 16, 235, 255]);
            let mut uv = vec![128; height.div_ceil(2) * 4];
            uv[4..8].copy_from_slice(&[90, 180, 240, 64]);
            let mut out = Vec::new();
            super::nv12_to_rgba(&y, &uv, 4, 4, height, &mut out);
            assert_eq!(out[..4], [
                egui::Color32::BLACK, egui::Color32::BLACK,
                egui::Color32::WHITE, egui::Color32::WHITE,
            ]);
            assert_color(out[8], reference(100, 90, 180, height >= 600));
            assert_color(out[10], reference(100, 240, 64, height >= 600));
        }
    }

    #[test]
    fn empty_or_over_limit_picture_clears_reused_pixels() {
        let max = crate::mp4::MAX_DIM as usize;
        for (w, h) in [(0, 3), (3, 0), (max + 1, 1), (1, max + 1)] {
            let mut out = vec![egui::Color32::LIGHT_GREEN; 9];
            super::nv12_to_rgba(&[], &[], 2, w, h, &mut out);
            assert!(out.is_empty());
        }
    }

    fn reference(y: u8, u: u8, v: u8, hd: bool) -> [u8; 3] {
        let (kr, kb) = if hd { (0.2126, 0.0722) } else { (0.299, 0.114) };
        let kg = 1.0 - kr - kb;
        let l = (f64::from(y) - 16.0) / 219.0;
        let cb = (f64::from(u) - 128.0) / 224.0;
        let cr = (f64::from(v) - 128.0) / 224.0;
        let r = l + 2.0 * (1.0 - kr) * cr;
        let b = l + 2.0 * (1.0 - kb) * cb;
        let g = (l - kr * r - kb * b) / kg;
        [r, g, b].map(|c| (255.0 * c).round().clamp(0.0, 255.0) as u8)
    }

    fn assert_color(actual: egui::Color32, expected: [u8; 3]) {
        let channels = [actual.r(), actual.g(), actual.b()];
        for (got, want) in channels.into_iter().zip(expected) {
            assert!(got.abs_diff(want) <= 1, "actual {channels:?}, expected {expected:?}");
        }
        assert_eq!(actual.a(), 255);
    }
}
