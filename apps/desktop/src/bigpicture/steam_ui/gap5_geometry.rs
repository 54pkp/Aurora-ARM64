//! Gap5 public geometry, in 1920-wide design pixels. No snapshot assets or platform I/O.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Menu { Gyro, Proton, Language, Resolution }

/// Logical units, not monitor pixel counts. Honor user zoom while ensuring that
/// the widest option sheet and at least one option fit; otherwise use the scrollable fallback.
pub(crate) fn reference_unit(w: f32, h: f32, ppp: f32, scale: f32, verified: bool, accessible: bool) -> Option<f32> {
    if !verified || accessible || ![w, h, ppp, scale].into_iter().all(|v| v.is_finite() && v > 0.0) {
        return None;
    }
    let unit = (w / 1920.0).clamp(0.5 * scale, scale / 1.5);
    (752.0 * unit <= w && 178.0 * unit <= h).then_some(unit)
}

impl Menu {
    pub(crate) fn width(self) -> f32 { match self { Self::Gyro => 532.0, Self::Proton => 613.0, Self::Language => 728.0, Self::Resolution => 532.0 } }
    pub(crate) fn height(self, i: usize, n: usize) -> f32 {
        match self {
            Self::Gyro if i > 0 && i + 1 < n => 114.0,
            Self::Gyro => 96.0,
            Self::Proton => 91.4,
            Self::Language | Self::Resolution => 92.0,
        }
    }
}

/// The shared sheet is fitted to the actual logical clip, not to the
/// reference resolution. Keep a full-width hit target and leave the font
/// independent of the card's compact width.
#[derive(Clone, Copy, Debug)]
pub(super) struct PickerMetrics {
    pub width: f32,
    pub max_height: f32,
    pub font_size: f32,
    pub padding: f32,
    pub compact: bool,
}

pub(super) fn picker_metrics(
    menu: Menu, width: f32, height: f32, unit: f32, text_pct: u8, min_hit: f32,
) -> Option<PickerMetrics> {
    if ![width, height, unit, min_hit].into_iter().all(|v| v.is_finite() && v > 0.0)
        || width < 2.0 * min_hit || height < min_hit
    {
        return None;
    }
    let gutter = (8.0 * unit).clamp(4.0, 24.0);
    let room_w = width - 2.0 * gutter.min((width - 2.0 * min_hit) * 0.5);
    let room_h = height - 2.0 * gutter.min((height - min_hit) * 0.5);
    let desired_w = menu.width() * unit;
    let card_w = desired_w.max(3.0 * min_hit).min(room_w);
    let font_size = (30.0 * unit).max(16.0) * super::settings_paint::text_scale_factor(text_pct);
    if !font_size.is_finite() {
        return None;
    }
    Some(PickerMetrics {
        width: card_w,
        max_height: room_h.max(min_hit),
        font_size,
        padding: (28.0 * unit).clamp(8.0, card_w * 0.12),
        compact: card_w < desired_w || room_h < 300.0 * unit,
    })
}

/// One row can wrap, but never be taller than the scroll viewport. Its text
/// budget is chosen before measuring so the option can always be revealed.
pub(super) fn picker_row_height(
    natural: f32, label: f32, padding: f32, min_hit: f32, viewport: f32,
) -> f32 {
    natural.max(label + 2.0 * padding).max(min_hit).min(viewport)
}

/// Two rear-paddle pairs in physical order, in the available binding pane.
/// Returns (left, width, optional gear-left) relative to the row, in UI points.
pub(crate) fn gap4_paddle_span(width: f32, u: f32, slot: usize) -> Option<(f32, f32, Option<f32>)> {
    if slot > 3 || !width.is_finite() || !u.is_finite() || u <= 0.0 || width < 760.0*u { return None; }
    let gap = 12.0*u;
    let half = (width-gap)*0.5;
    let x = (slot%2) as f32*(half+gap);
    let gear = (slot == 3).then_some(x+half-72.0*u);
    Some((x, half, gear))
}

/// Keep the focused option visible on entry/navigation. Wheel scroll is independent until focus moves.
pub(crate) fn scroll(last: Option<(usize, f32)>, index: usize, a: f32, b: f32, viewport: f32, total: f32, wheel: f32) -> f32 {
    let prev = last.map_or(0.0, |(_, y)| y);
    let target = if last.is_none_or(|(i, _)| i != index) {
        if a < prev { a } else if b > prev + viewport { b - viewport } else { prev }
    } else { prev };
    (target - wheel).clamp(0.0, (total - viewport).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w07_picker_compact_metrics_keep_text_size_and_hit_floor() {
        let target = 44.0;
        for menu in [Menu::Gyro, Menu::Proton, Menu::Language, Menu::Resolution] {
            for (w, h, u) in [(1920.0, 1080.0, 1.0), (1352.0, 760.0, 1.0 / 1.42), (255.0, 172.0, 0.9)] {
                let regular = picker_metrics(menu, w, h, u, 100, target).unwrap();
                let medium = picker_metrics(menu, w, h, u, 125, target).unwrap();
                let large = picker_metrics(menu, w, h, u, 150, target).unwrap();
                assert!((medium.font_size - regular.font_size * 1.25).abs() < 0.001);
                assert!(large.width <= w && large.max_height <= h);
                assert_eq!(large.width, regular.width);
                assert!((large.font_size - regular.font_size * 1.5).abs() < 0.001);
                assert!(large.width - 2.0 * large.padding >= target);
                assert!(picker_row_height(menu.height(0, 5) * u, large.font_size * 2.0, 7.0, target, large.max_height) >= target);
                assert!(picker_row_height(30.0, 600.0, 7.0, target, large.max_height) <= large.max_height);
            }
        }
        assert!(picker_metrics(Menu::Language, 255.0, 172.0, 0.9, 150, target).unwrap().compact);
        assert!(picker_metrics(Menu::Language, 87.0, 200.0, 1.0, 150, target).is_none());
        assert!(picker_metrics(Menu::Language, 300.0, 43.0, 1.0, 100, target).is_none());
        assert!(picker_metrics(Menu::Language, f32::NAN, 200.0, 1.0, 100, target).is_none());
    }

    #[test]
    fn w195_gap4_sheet_width_rows_and_paired_control_clearance() {
        assert_eq!(Menu::Language.width(),728.0);
        assert_eq!(Menu::Resolution.width(),532.0);
        assert_eq!(Menu::Language.height(12,28),Menu::Resolution.height(1,2));
        let (left,half,_) = gap4_paddle_span(1000.0,1.0,0).unwrap();
        let (right,other,gear) = gap4_paddle_span(1000.0,1.0,3).unwrap();
        assert!(left+half < right && right+other <= 1000.0);
        assert!(gear.unwrap()-right >= 200.0 && right+other-gear.unwrap() >= 44.0);
        assert_eq!(gap4_paddle_span(760.0,1.0,2).unwrap().0,left);
        assert_eq!(gap4_paddle_span(390.0,0.5,3).unwrap().2,Some(354.0));
        assert_eq!(gap4_paddle_span(700.0,1.0,2),None);
        assert_eq!(gap4_paddle_span(1000.0,1.0,4),None);
        assert_eq!(gap4_paddle_span(f32::NAN,1.0,3),None);
    }
    #[test]
    fn option_geometry_uses_available_points_and_preserves_accessibility() {
        assert_eq!(reference_unit(1920., 924., 1., 1.8, true, false), Some(1.));
        assert_eq!(reference_unit(960., 540., 2., 0.9, true, false), Some(0.5));
        for (width,height) in [(1280.,720.),(1920.,1080.),(2560.,1440.),(3840.,2160.)] {
            for ppp in [1.,1.25,1.5,2.] {
                for zoom in [1.,1.25,1.5,1.75,2.] {
                    let (w,h) = (width / ppp, height / ppp);
                    let u = reference_unit(w,h,ppp,zoom / ppp,true,false).unwrap();
                    assert!(Menu::Language.width()*u < w && 178.*u <= h);
                    assert_eq!(reference_unit(w,h,ppp,zoom / ppp,false,false),None);
                }
            }
        }
        for (w,h,p,s,v,a) in [(1920.,1080.,1.,1.8,false,false),(1920.,1080.,1.,1.8,true,true),
            (320.,200.,1.,2.,true,false),(1920.,90.,1.,1.8,true,false),
            (1920.,1080.,f32::NAN,1.8,true,false)] {
            assert_eq!(reference_unit(w,h,p,s,v,a), None);
        }
    }
    #[test]
    fn w194_gap5_measured_gyro_and_proton_rows_scale_without_fake_options() {
        assert_eq!((Menu::Gyro.width(), Menu::Proton.width()), (532.,613.));
        assert_eq!((Menu::Gyro.height(0,4), Menu::Gyro.height(1,4), Menu::Gyro.height(3,4)), (96.,114.,96.));
        assert_eq!(Menu::Proton.height(1,2), Menu::Proton.height(18,20));
    }
    #[test]
    fn w194_gap5_wheel_and_focus_clamp_at_list_edges() {
        assert_eq!(scroll(None,5,500.,600.,300.,1200.,0.),300.);
        assert_eq!(scroll(Some((5,300.)),5,500.,600.,300.,1200.,-180.),480.);
        assert_eq!(scroll(Some((5,480.)),1,100.,200.,300.,1200.,0.),100.);
        assert_eq!(scroll(Some((1,100.)),1,100.,200.,300.,1200.,-9999.),900.);
        assert_eq!(scroll(None,0,0.,90.,300.,180.,-120.),0.);
    }
}
