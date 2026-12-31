//! Inspect the actual latest epaint texture, not the plugin's DOM or a label.
use super::{H, Result, W, renderer::PaintFrame};
use base64::{Engine, engine::general_purpose::STANDARD};
use egui::ColorImage;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use serde_json::{Value, json};
use std::sync::Mutex;

#[derive(Clone, Copy)]
pub enum Target {
    Pending,
    Receipt { png: bool },
    Cancel,
}

fn inspect(img: &ColorImage, target: Target) -> Result<Option<Value>> {
    if img.size != [W as usize, H as usize] {
        return Err("frame dimensions");
    }
    let band = img[(24, 20)];
    if band.r() > 140 && band.g() < 80 {
        return Err("synthetic rejection or event mismatch");
    }
    if matches!(target, Target::Pending) {
        // The synthetic ESM paints #245686 only while apply_probe(1)
        // is unanswered. A blank startup snapshot is not a replay gate.
        let pending = band.r().abs_diff(0x24) <= 8
            && band.g().abs_diff(0x56) <= 8
            && band.b().abs_diff(0x86) <= 8;
        return Ok(pending.then(|| json!({"size":img.size,"pending":true})));
    }
    let Target::Receipt { png } = target else {
        // Only the explicit synthetic watchdog rejection paints this band.
        let cancelled = band.r().abs_diff(0xe7) <= 8
            && band.g().abs_diff(0xaf) <= 8
            && band.b().abs_diff(0x3c) <= 8;
        return Ok(cancelled.then(|| json!({"size":img.size,"cancelled":true})));
    };
    if !(band.g() > 120 && band.r() < 80 && band.b() < 140) {
        return Ok(None);
    }
    let mut masks = Vec::new();
    let mut counts = Vec::new();
    for i in 0..8 {
        let mut mask = Vec::new();
        let base = 28 + i * 52;
        for y in 72..136 {
            for x in base..base + 52 {
                let c = img[(x, y)];
                mask.push(c.r() > 155 && c.g() > 155 && c.b() > 155);
            }
        }
        counts.push(mask.iter().filter(|v| **v).count());
        masks.push(mask);
    }
    let distance = |i: usize, j: usize| {
        masks[i]
            .iter()
            .zip(&masks[j])
            .filter(|(a, b)| a != b)
            .count()
    };
    let same = distance(0, 6);
    let mut distinct = usize::MAX;
    let mut replacement = usize::MAX;
    for i in 0..6 {
        replacement = replacement.min(distance(i, 7));
        for j in 0..i {
            distinct = distinct.min(distance(i, j))
        }
    }
    let mut report = json!({"size":img.size,"label":"确认回执事件","ink_pixels":counts,
        "repeat_difference":same,"min_distinct_difference":distinct,"min_replacement_difference":replacement});
    if png {
        let mut bytes = Vec::new();
        let raw: Vec<_> = img
            .pixels
            .iter()
            .flat_map(|p| p.to_srgba_unmultiplied())
            .collect();
        PngEncoder::new(&mut bytes)
            .write_image(&raw, W, H, ExtendedColorType::Rgba8)
            .map_err(|_| "PNG encode")?;
        report["png_base64"] = Value::String(STANDARD.encode(bytes));
    }
    if counts[..7].iter().any(|&n| n < 35 || n > 1500)
        || same > 10
        || distinct < 32
        || replacement < 32
    {
        eprintln!("synthetic glyph check failed: {report}");
        return Err("synthetic glyph geometry");
    }
    Ok(Some(report))
}

pub async fn wait(slot: &Mutex<Option<PaintFrame>>, target: Target) -> Result<Value> {
    let wait = async {
        loop {
            let frame = slot.lock().unwrap().take();
            if let Some(frame) = frame
                && let Some(report) = inspect(&frame.image, target)?
            {
                return Ok(report);
            }
            // Only the synthetic assertion waits for the composite.
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let (mut frame, timing) = super::bounded(6, "native frame wait", wait).await?;
    if let Some(timing) = timing {
        frame["tcg"] = timing;
    }
    Ok(frame)
}
