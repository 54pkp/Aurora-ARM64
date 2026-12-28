/// Software counterpart of the two-pass GPU kernel. The supplied frame is
/// already composited up to the marker, not the final frame. Only the requested
/// rectangle is replaced; taps may see real neighbors beyond its clip.
pub(crate) fn blur_rgba8(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    rect: Rect,
    kernel: &BlurKernel,
) -> bool {
    if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        || width == 0
        || height == 0
        || width.saturating_mul(height) > 16_777_216
        || !rect.is_finite()
        || !rect.is_positive()
    {
        return false;
    }
    let x0 = rect.min.x.round().clamp(0.0, width as f32) as usize;
    let x1 = rect.max.x.round().clamp(0.0, width as f32) as usize;
    let y0 = rect.min.y.round().clamp(0.0, height as f32) as usize;
    let y1 = rect.max.y.round().clamp(0.0, height as f32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return false;
    }
    // The validated nonempty frame has at most 16,777,216 pixels, so both
    // dimensions and all clipped coordinates fit the shared i32 geometry.
    let [_, top, _, halo_height] = expand_scissor(
        [x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32],
        [width as i32, height as i32],
        0,
        kernel.radius.min(height) as i32,
    );
    let (top, bottom) = (top as usize, (top + halo_height) as usize);
    let stride = (x1 - x0) * 4;
    let mut tmp = vec![0u8; (bottom - top) * stride];
    for y in top..bottom {
        for x in x0..x1 {
            let mut out = [0.0f32; 4];
            for c in 0..4 {
                out[c] = f32::from(rgba[(y * width + x) * 4 + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y * width + x.saturating_sub(i)) * 4;
                let b = (y * width + (x + i).min(width - 1)) * 4;
                for c in 0..4 {
                    out[c] += (f32::from(rgba[a + c]) + f32::from(rgba[b + c])) * kernel.weights[i];
                }
            }
            let off = (y - top) * stride + (x - x0) * 4;
            for c in 0..4 {
                tmp[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let k = (x - x0) * 4;
            let mut out = [0.0f32; 4];
            for c in 0..4 {
                out[c] = f32::from(tmp[(y - top) * stride + k + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y.saturating_sub(i) - top) * stride + k;
                let b = ((y + i).min(height - 1) - top) * stride + k;
                for c in 0..4 {
                    out[c] += (f32::from(tmp[a + c]) + f32::from(tmp[b + c])) * kernel.weights[i];
                }
            }
            let off = (y * width + x) * 4;
            // Match Glow's BackgroundGlass final color mask: kernel RGB is
            // unchanged; destination alpha is not filtered into the window.
            let channels = if kernel.preserve_destination_alpha { 3 } else { 4 };
            for c in 0..channels {
                rgba[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    true
}
