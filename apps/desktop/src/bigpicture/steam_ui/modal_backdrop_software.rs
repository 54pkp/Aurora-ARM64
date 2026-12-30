/// Software counterpart of the two-pass GPU kernel. The supplied frame is
/// already composited up to the marker, not the final frame. Only the requested
/// rectangle is replaced; taps may see real neighbors beyond its clip.
pub(crate) fn blur_rgba8(
    rgba: &mut [u8], width: usize, height: usize, rect: Rect, kernel: &BlurKernel,
) -> bool {
    blur_from(rgba, None, width, height, rect, kernel)
}

fn valid_kernel(kernel: &BlurKernel) -> bool {
    if kernel.radius == 0 || kernel.radius >= kernel.weights.len() {
        return false;
    }
    let slice = &kernel.weights[..=kernel.radius];
    if !slice.iter().all(|w| w.is_finite() && *w >= 0.0) {
        return false;
    }
    let sum = slice[0] + 2.0 * slice[1..].iter().sum::<f32>();
    sum.is_finite() && (sum - 1.0).abs() <= 1e-3
}

fn pixel_rect(width: usize, height: usize, len: usize, rect: Rect)
    -> Option<[usize; 4]>
{
    if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(len)
        || width == 0 || height == 0 || width.saturating_mul(height) > 16_777_216
        || !rect.is_finite() || !rect.is_positive()
    { return None; }
    let x0 = rect.min.x.round().clamp(0.0, width as f32) as usize;
    let x1 = rect.max.x.round().clamp(0.0, width as f32) as usize;
    let y0 = rect.min.y.round().clamp(0.0, height as f32) as usize;
    let y1 = rect.max.y.round().clamp(0.0, height as f32) as usize;
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

/// Software counterpart of a proven disjoint body/footer pair: both halos
/// sample one current, pre-glass root. Never use the first blurred body as
/// the second footer source. Invalid/overlapping rounded apertures leave
/// the destination untouched, just as a rejected GPU pair keeps dim only.
pub(crate) fn blur_rgba8_pair(
    rgba: &mut [u8], width: usize, height: usize, body: Rect, footer: Rect, kernel: &BlurKernel,
) -> bool {
    if !valid_kernel(kernel) { return false; }
    let Some([ax0, ay0, ax1, ay1]) = pixel_rect(width, height, rgba.len(), body) else { return false; };
    let Some([bx0, by0, bx1, by1]) = pixel_rect(width, height, rgba.len(), footer) else { return false; };
    if !(ax1 <= bx0 || bx1 <= ax0 || ay1 <= by0 || by1 <= ay0) { return false; }
    let source = rgba.to_vec();
    blur_from(rgba, Some(&source), width, height, body, kernel)
        && blur_from(rgba, Some(&source), width, height, footer, kernel)
}

fn blur_from(
    rgba: &mut [u8], source: Option<&[u8]>, width: usize, height: usize,
    rect: Rect, kernel: &BlurKernel,
) -> bool {
    if !valid_kernel(kernel) { return false; }
    let Some([x0,y0,x1,y1]) = pixel_rect(width, height, rgba.len(), rect) else { return false; };
    if source.is_some_and(|pixels| pixels.len() != rgba.len()) { return false; }
    // Single-region horizontal reads complete before any destination writes;
    // a paired execution instead has the explicitly immutable root sample.
    let input = source.unwrap_or(&*rgba);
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
    // Match Glow's BackgroundGlass/D01 final color mask: kernel RGB is
    // unchanged; destination alpha is not filtered into the window when preserved.
    let channels = if kernel.preserve_destination_alpha { 3 } else { 4 };
    let mut tmp = vec![0u8; (bottom - top) * stride];
    for y in top..bottom {
        for x in x0..x1 {
            let mut out = [0.0f32; 4];
            for c in 0..channels {
                out[c] = f32::from(input[(y * width + x) * 4 + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y * width + x.saturating_sub(i)) * 4;
                let b = (y * width + (x + i).min(width - 1)) * 4;
                for c in 0..channels {
                    out[c] += (f32::from(input[a + c]) + f32::from(input[b + c])) * kernel.weights[i];
                }
            }
            let off = (y - top) * stride + (x - x0) * 4;
            for c in 0..channels {
                tmp[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let k = (x - x0) * 4;
            let mut out = [0.0f32; 4];
            for c in 0..channels {
                out[c] = f32::from(tmp[(y - top) * stride + k + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y.saturating_sub(i) - top) * stride + k;
                let b = ((y + i).min(height - 1) - top) * stride + k;
                for c in 0..channels {
                    out[c] += (f32::from(tmp[a + c]) + f32::from(tmp[b + c])) * kernel.weights[i];
                }
            }
            let off = (y * width + x) * 4;
            for c in 0..channels {
                rgba[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    true
}
