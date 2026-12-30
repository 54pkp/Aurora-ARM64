//! Passive, independently drawn handheld illustration for View Layout.
//! No texture/asset, input hit area, binding, identity, or hardware state is
//! read here. The parent owns the actual callouts and the surrounding material.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};

const WIDTH: f32 = 860.0;
const HEIGHT: f32 = 350.0;
const OUTLINE: Color32 = Color32::from_rgb(139, 146, 154);
const EDGE: Color32 = Color32::from_rgb(131, 138, 146);
const DETAIL: Color32 = Color32::from_rgb(123, 131, 140);

#[derive(Clone, Copy)]
struct Fit {
    origin: Pos2,
    unit: f32,
}

impl Fit {
    fn new(bounds: Rect) -> Option<Self> {
        if !bounds.is_finite() || !bounds.is_positive() {
            return None;
        }
        let unit = (bounds.width() / WIDTH).min(bounds.height() / HEIGHT);
        // Skip an illegible fragment or an absurdly large synthetic extent
        // rather than generating subpixel/overflowing geometry.
        if !unit.is_finite() || !(0.10..=64.0).contains(&unit) {
            return None;
        }
        let origin = bounds.center() - vec2(WIDTH, HEIGHT) * (unit * 0.5);
        let far = origin + vec2(WIDTH, HEIGHT) * unit;
        if !origin.x.is_finite() || !origin.y.is_finite()
            || !far.x.is_finite() || !far.y.is_finite()
        {
            return None;
        }
        Some(Self { origin, unit })
    }

    fn at(self, (x, y): (f32, f32)) -> Pos2 {
        self.origin + vec2(x, y) * self.unit
    }

    fn rect(self, min: (f32, f32), max: (f32, f32)) -> Rect {
        Rect::from_min_max(self.at(min), self.at(max))
    }
}

struct Ink {
    painter: Painter,
    fit: Fit,
}

impl Ink {
    fn stroke(&self, width: f32, color: Color32) -> Stroke {
        Stroke::new(width * self.fit.unit, color)
    }

    fn outline(&self, points: &[(f32, f32)], closed: bool, stroke: Stroke) {
        let points: Vec<_> = points.iter().copied().map(|p| self.fit.at(p)).collect();
        self.painter.add(if closed {
            Shape::closed_line(points, stroke)
        } else {
            Shape::line(points, stroke)
        });
    }

    fn rect(&self, min: (f32, f32), max: (f32, f32), radius: f32, stroke: Stroke) {
        let radius = (radius * self.fit.unit).round().clamp(0.0, 255.0) as u8;
        self.painter.rect_stroke(
            self.fit.rect(min, max),
            CornerRadius::same(radius),
            stroke,
            StrokeKind::Inside,
        );
    }

    fn circle(&self, xy: (f32, f32), radius: f32, stroke: Stroke) {
        self.painter.circle_stroke(self.fit.at(xy), radius * self.fit.unit, stroke);
    }

    fn mark(&self, xy: (f32, f32), segments: &[(f32, f32)], stroke: Stroke) {
        let points: Vec<_> = segments.iter().map(|&(x, y)| (xy.0 + x, xy.1 + y)).collect();
        self.outline(&points, false, stroke);
    }

    // Small, generic vector letters avoid any icon pack or font-texture
    // dependency, and keep the ink inside the corresponding physical key.
    fn face_key(&self, xy: (f32, f32), key: char) {
        self.circle(xy, 10.6, self.stroke(1.1, OUTLINE));
        let lettering = self.stroke(1.35, DETAIL);
        match key {
            'A' => {
                self.mark(xy, &[(-3.4, 4.4), (0.0, -4.5), (3.4, 4.4)], lettering);
                self.mark(xy, &[(-2.1, 1.4), (2.1, 1.4)], lettering);
            }
            'B' => {
                self.mark(xy, &[(-2.8, 4.2), (-2.8, -4.2), (1.1, -4.2),
                    (2.7, -3.0), (2.7, -1.4), (1.2, 0.0), (-2.8, 0.0)], lettering);
                self.mark(xy, &[(1.2, 0.0), (3.0, 1.4), (3.0, 2.8),
                    (1.5, 4.2), (-2.8, 4.2)], lettering);
            }
            'X' => {
                self.mark(xy, &[(-3.1, -4.2), (3.1, 4.2)], lettering);
                self.mark(xy, &[(3.1, -4.2), (-3.1, 4.2)], lettering);
            }
            'Y' => {
                self.mark(xy, &[(-3.0, -4.2), (0.0, 0.0), (3.0, -4.2)], lettering);
                self.mark(xy, &[(0.0, 0.0), (0.0, 4.2)], lettering);
            }
            _ => unreachable!("fixed physical key"),
        }
    }
}

/// A short analytic arc, not a traced image/path asset. Independent corner
/// radii give a broad top and rounded grips without distorting the screen.
fn arc(points: &mut Vec<(f32, f32)>, center: (f32, f32), radius: (f32, f32), start: f32, end: f32) {
    for step in 0..=16 {
        let angle = (start + (end - start) * step as f32 / 16.0).to_radians();
        points.push((
            center.0 + radius.0 * angle.cos(),
            center.1 + radius.1 * angle.sin(),
        ));
    }
}

/// Paint the device only, aspect-fit within the provided panel at any UI
/// scale. A transparent screen is an outline, never another background.
pub(super) fn paint_handheld(p: &Painter, bounds: Rect) {
    let Some(fit) = Fit::new(bounds) else { return; };
    let clip = p.clip_rect().intersect(bounds);
    if !clip.is_finite() || !clip.is_positive() {
        return;
    }
    let ink = Ink { painter: p.with_clip_rect(clip), fit };
    let rim = ink.stroke(1.15, OUTLINE);
    let secondary = ink.stroke(1.05, EDGE);
    let fine = ink.stroke(1.0, DETAIL);

    // Raised shoulder caps wrap gently into the front shell. Mirror only
    // these physical primitives, rather than mirroring the face lettering.
    let mut shoulder = Vec::new();
    arc(&mut shoulder, (70.0, 60.0), (65.0, 55.0), 210.0, 270.0);
    shoulder.extend([(128.0, 5.0), (132.0, 6.0), (134.0, 9.0), (134.0, 14.0)]);
    let right_shoulder: Vec<_> = shoulder.iter().map(|&(x, y)| (WIDTH - x, y)).collect();
    ink.outline(&shoulder, false, secondary);
    ink.outline(&right_shoulder, false, secondary);
    for (x, w) in [(212.0, 17.0), (243.0, 17.0), (626.0, 17.0)] {
        ink.outline(&[(x, 14.0), (x, 10.5), (x + w, 10.5), (x + w, 14.0)], false, fine);
    }

    let mut body = Vec::new();
    arc(&mut body, (66.0, 75.0), (62.0, 61.0), 180.0, 270.0);
    arc(&mut body, (794.0, 75.0), (62.0, 61.0), 270.0, 360.0);
    arc(&mut body, (764.0, 258.0), (92.0, 88.0), 0.0, 90.0);
    arc(&mut body, (96.0, 258.0), (92.0, 88.0), 90.0, 180.0);
    ink.outline(&body, true, rim);

    // The screen is the largest negative-space region. There is no fill
    // under it or under the surrounding shell; callers own the backdrop.
    ink.rect((201.0, 38.0), (659.0, 324.0), 0.0, secondary);

    // Two analog caps, inner ring inset, square touch surfaces with softly
    // rounded corners, and discreet upper/lower auxiliary menu keys.
    for x in [133.0, 727.0] {
        ink.circle((x, 81.0), 23.5, rim);
        ink.circle((x, 81.0), 17.7, fine);
    }
    for x in [82.0, 686.0] {
        ink.rect((x, 131.0), (x + 92.0, 223.0), 13.0, rim);
    }
    for x in [90.0, 744.0] {
        ink.rect((x, 26.0), (x + 30.0, 40.0), 7.0, rim);
    }
    // Generic overlapping view rectangles and hamburger (not a logo).
    ink.rect((101.0, 30.0), (108.5, 35.0), 0.5, fine);
    ink.rect((104.0, 32.0), (112.0, 37.0), 0.5, fine);
    for y in [30.0, 33.0, 36.0] {
        ink.outline(&[(755.0, y), (763.0, y)], false, fine);
    }
    for x in [128.0, 686.0] {
        ink.rect((x, 240.0), (x + 46.0, 258.0), 9.0, rim);
    }
    // A neutral home outline replaces a potentially branded lower key.
    ink.outline(&[(145.0, 248.0), (151.0, 244.0), (157.0, 248.0),
        (155.0, 248.0), (155.0, 253.0), (147.0, 253.0), (147.0, 248.0)],
        true, fine);
    for x in [701.0, 709.0, 717.0] {
        ink.painter.circle_filled(ink.fit.at((x, 249.0)), 1.9 * ink.fit.unit, DETAIL);
    }

    // Single cross-shaped, chamfered directional rocker.
    ink.outline(&[
        (46.0, 38.0), (62.0, 38.0), (62.0, 55.0), (66.0, 59.0),
        (84.0, 59.0), (84.0, 75.0), (66.0, 75.0), (62.0, 79.0),
        (62.0, 97.0), (46.0, 97.0), (46.0, 79.0), (42.0, 75.0),
        (24.0, 75.0), (24.0, 59.0), (42.0, 59.0), (46.0, 55.0),
    ], true, rim);
    for (xy, key) in [
        ((804.0, 40.0), 'Y'), ((780.0, 65.0), 'X'),
        ((830.0, 65.0), 'B'), ((804.0, 90.0), 'A'),
    ] {
        ink.face_key(xy, key);
    }
}

/// Neutral pictogram for an unavailable layout. This deliberately does not
/// draw any button, shortcut, action, physical model or focus target.
pub(super) fn paint_unmapped(p: &Painter, bounds: Rect, desktop: bool) {
    if !bounds.is_finite() || !bounds.is_positive() { return; }
    let clip = p.clip_rect().intersect(bounds);
    if !clip.is_finite() || !clip.is_positive() { return; }
    let p = p.with_clip_rect(clip);
    let point = |x: f32,y: f32| pos2(bounds.left()+x*bounds.width(),bounds.top()+y*bounds.height());
    let stroke = Stroke::new((bounds.width()*0.004).clamp(1.0,3.0),OUTLINE);
    if desktop {
        // A screen-shaped surface icon only, not a keyboard/mouse assignment.
        p.rect_stroke(Rect::from_min_max(point(0.17,0.08),point(0.83,0.77)),
            CornerRadius::same(4),stroke,StrokeKind::Inside);
        p.line_segment([point(0.50,0.77),point(0.50,0.92)],stroke);
        p.line_segment([point(0.37,0.92),point(0.63,0.92)],stroke);
    } else {
        // Generic logical outline, deliberately not an inferred Xbox, Steam
        // Deck or Odin chassis. No marks even at customary button positions.
        let outline=[(0.07,0.77),(0.14,0.27),(0.23,0.12),(0.36,0.11),(0.43,0.18),
            (0.57,0.18),(0.64,0.11),(0.77,0.12),(0.86,0.27),(0.93,0.77),
            (0.91,0.91),(0.83,0.93),(0.69,0.68),(0.61,0.64),(0.39,0.64),
            (0.31,0.68),(0.17,0.93),(0.09,0.91)];
        p.add(Shape::closed_line(outline.into_iter().map(|(x,y)|point(x,y)).collect(),stroke));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m27i_unmapped_pictograms_have_no_physical_key_or_fill() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let viewport=Rect::from_min_size(Pos2::ZERO,vec2(1400.0,900.0));
        for (size,desktop) in [(vec2(400.0,188.0),false),(vec2(600.0,282.0),true),
            (vec2(170.0,80.0),false),(vec2(170.0,80.0),true)] {
            let bounds=Rect::from_min_size(pos2(80.0,70.0),size);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(viewport),..Default::default()},|ui|{
                paint_unmapped(ui.painter(),bounds,desktop);
            });
            let marks:Vec<_>=out.shapes.iter().filter(|shape|shape.clip_rect==bounds).collect();
            assert_eq!(marks.len(),if desktop{3}else{1});
            for mark in marks {
                assert!(bounds.expand(0.01).contains_rect(mark.shape.visual_bounding_rect()));
                match &mark.shape {
                    Shape::Rect(r)=>assert_eq!(r.fill,Color32::TRANSPARENT),
                    Shape::Path(p)=>assert_eq!(p.fill,Color32::TRANSPARENT),
                    Shape::LineSegment{..}=>{},
                    _=>panic!("no fabricated key, action, label or image in unmapped overview"),
                }
            }
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w50_handheld_device_vector_is_bounded_nonempty_and_screen_transparent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1800.0, 1200.0));
        // Includes native-sized, 150%, short and tall letterboxed panels.
        for size in [vec2(850.0, 342.0), vec2(1275.0, 513.0),
                     vec2(600.0, 160.0), vec2(200.0, 350.0)] {
            let bounds = Rect::from_min_size(pos2(40.0, 50.0), size);
            let clip = bounds.shrink(3.0);
            let fit = Fit::new(bounds).expect("visible device");
            let screen = fit.rect((201.0, 38.0), (659.0, 324.0));
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), ..Default::default()
            }, |ui| {
                paint_handheld(&ui.painter().with_clip_rect(clip), bounds);
            });
            let drawn: Vec<_> = output.shapes.iter().filter(|shape|
                shape.clip_rect == clip && !matches!(shape.shape, Shape::Noop)).collect();
            assert!(drawn.len() > 30, "real detailed device ink at {size:?}");
            let mut has_screen = false;
            for item in drawn {
                let rect = item.shape.visual_bounding_rect();
                assert!(rect.is_finite() && bounds.expand(0.01).contains_rect(rect),
                    "device ink {rect:?} exceeds supplied {bounds:?}");
                match &item.shape {
                    Shape::Rect(r) => {
                        assert_eq!(r.fill, Color32::TRANSPARENT);
                        has_screen |= r.rect == screen;
                    }
                    Shape::Path(path) => assert_eq!(path.fill, Color32::TRANSPARENT),
                    Shape::Circle(circle) => assert!(circle.fill == Color32::TRANSPARENT
                        || circle.radius <= 2.0 * fit.unit),
                    _ => panic!("unexpected material or asset in passive device drawing"),
                }
            }
            assert!(has_screen, "device screen remains real transparent outline");
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w50_handheld_device_passive_vector_drops_invalid_tiny_and_empty_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 650.0));
        let clip = Rect::from_min_size(pos2(40.0, 50.0), vec2(810.0, 500.0));
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(viewport), ..Default::default()
        }, |ui| {
            let p = ui.painter().with_clip_rect(clip);
            let layer = p.layer_id();
            let count = || ui.ctx().graphics(|g| g.get(layer).map_or(0, |list| list.next_idx().0));
            let before = count();
            for bad in [
                Rect::NOTHING,
                Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(400.0, 300.0)),
                Rect::from_min_size(pos2(90.0, 100.0), vec2(12.0, 9.0)),
                Rect::from_min_size(pos2(90.0, 100.0), vec2(40.0, 600.0)),
                Rect::from_min_size(pos2(1000.0, 1000.0), vec2(850.0, 342.0)),
            ] {
                paint_handheld(&p, bad);
                assert_eq!(count(), before, "invalid bounds may not register any device shapes");
            }
        });
        assert!(!output.shapes.iter().any(|shape|
            shape.clip_rect == clip && !matches!(shape.shape, Shape::Noop)));
        textures.finish(&mut output);
    }
}
