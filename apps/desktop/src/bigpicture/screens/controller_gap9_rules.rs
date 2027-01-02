//! Single-column editable R5 command sheet. Coordinates are relative to the page viewport.
//! P14 owns the adjacent six-mode flyout. No reference image or per-frame hit map.
pub(crate) const ROW: f32 = 91.0;
const WIDTH: f32 = 532.0;
const GROUP: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Press,
    Main,
    RenameUnavailable,
    ClearMain,
    RestoreSimple,
    Sub,
    Timing,
    Cancel,
}
pub(crate) const MENU: [Command; 8] = [
    Command::Press,
    Command::Main,
    Command::RenameUnavailable,
    Command::ClearMain,
    Command::RestoreSimple,
    Command::Sub,
    Command::Timing,
    Command::Cancel,
];
impl Command {
    pub(crate) fn enabled(self, main_bound: bool, has_override: bool) -> bool {
        match self {
            Self::RenameUnavailable => false,
            Self::ClearMain => main_bound,
            Self::RestoreSimple => has_override,
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sheet {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Sheet {
    pub(crate) fn row(self, i: usize, u: f32) -> Self {
        let breaks = (i >= 4) as u8 + (i >= 7) as u8;
        Self {
            y: self.y + (i as f32 * ROW + f32::from(breaks) * GROUP) * u,
            h: ROW * u,
            ..self
        }
    }
}
// Hardware, skin and accessibility are gated by the caller. Reject cropped content rather
// than sacrificing a real hit target or borrowing space from shared navigation chrome.
pub(crate) fn sheet(w: f32, h: f32, u: f32) -> Option<Sheet> {
    if ![w, h, u].into_iter().all(|v| v.is_finite() && v > 0.0) {
        return None;
    }
    let width = WIDTH * u;
    let height = (8.0 * ROW + 2.0 * GROUP) * u;
    if w < width + 32.0 * u || h < height + 40.0 * u {
        return None;
    }
    Some(Sheet {
        x: (w - width) * 0.5,
        y: (h - height) * 0.5 + 4.0 * u,
        w: width,
        h: height,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap9_centered_menu_has_eight_nonoverlapping_rows_and_two_group_breaks() {
        let p = sheet(1920.0, 920.0, 1.0).unwrap();
        assert_eq!(
            p,
            Sheet {
                x: 694.,
                y: 96.,
                w: 532.,
                h: 736.
            }
        );
        for i in 0..MENU.len() {
            let r = p.row(i, 1.0);
            assert_eq!((r.x, r.w, r.h), (694., 532., 91.));
            if i > 0 {
                let prev = p.row(i - 1, 1.0);
                assert_eq!(
                    r.y - prev.y - prev.h,
                    if matches!(i, 4 | 7) { 4.0 } else { 0.0 }
                );
            }
            assert!(r.y >= p.y && r.y + r.h <= p.y + p.h);
        }
        let r = p.row(7, 1.0);
        assert_eq!(r.y + r.h, p.y + p.h);
    }
    #[test]
    fn w196_gap9_geometry_scales_and_declines_clipped_nonfinite_hosts() {
        let p = sheet(960.0, 460.0, 0.5).unwrap();
        assert_eq!(
            p,
            Sheet {
                x: 347.,
                y: 48.,
                w: 266.,
                h: 368.
            }
        );
        assert_eq!(p.row(5, 0.5).y, 277.5);
        for (w, h, u) in [
            (550., 920., 1.),
            (1920., 750., 1.),
            (1920., 920., f32::NAN),
            (f32::INFINITY, 920., 1.),
            (1920., 0., 1.),
        ] {
            assert!(sheet(w, h, u).is_none());
        }
    }
    #[test]
    fn w196_gap9_unavailable_commands_do_not_get_activation_slots() {
        use Command::*;
        let enabled = |m, o| {
            MENU.into_iter()
                .filter(|c| c.enabled(m, o))
                .collect::<Vec<_>>()
        };
        assert_eq!(enabled(false, false), [Press, Main, Sub, Timing, Cancel]);
        assert_eq!(
            enabled(true, true),
            [Press, Main, ClearMain, RestoreSimple, Sub, Timing, Cancel]
        );
        assert!(!RestoreSimple.enabled(true, false) && !ClearMain.enabled(false, true));
    }
    #[test]
    fn m29e_gap9_menu_slots_and_high_scale_bounds_stay_consistent() {
        use Command::*;
        assert_eq!(MENU[0], Press);
        assert_eq!(MENU[1], Main);
        assert_eq!(MENU[5], Sub);
        assert_eq!(MENU[6], Timing);
        assert_eq!(MENU[7], Cancel);
        for (main_bound, has_override) in [(false, false), (true, false), (false, true), (true, true)] {
            assert!(Press.enabled(main_bound, has_override));
            assert!(Main.enabled(main_bound, has_override));
            assert!(Sub.enabled(main_bound, has_override));
            assert!(Timing.enabled(main_bound, has_override));
            assert!(Cancel.enabled(main_bound, has_override));
            assert!(!RenameUnavailable.enabled(main_bound, has_override));
        }
        for u in [1.0_f32, 1.25, 1.42, 1.5] {
            let w = 1353.5 * u;
            let h = 761.5 * u;
            // At 1:1 viewport height < 776*u, sheet declines cleanly rather than cropping rows.
            assert!(sheet(w, h, u).is_none());
            let fit_h = 800.0 * u;
            let s = sheet(w, fit_h, u).expect("tall viewport fits all eight rows");
            for i in 0..MENU.len() {
                let r = s.row(i, u);
                assert!(r.x >= 0.0 && r.x + r.w <= w);
                assert!(r.y >= 0.0 && r.y + r.h <= fit_h);
            }
        }
    }
}

#[cfg(test)]
mod m55n_fitted_exit {
    use super::*;
    use egui::{Rect, pos2, vec2};
    use crate::bigpicture::paint::MIN_HIT_TARGET_PX;

    #[test]
    fn m55n_caller_fit_keeps_exit_whole_or_declines_before_tiny_targets() {
        // Exercise the real caller's fit, not a hand-selected unit. At a
        // large UI scale, geometry (not the requested scale) limits the sheet.
        let mut admitted = 0;
        let mut declined = 0;
        for (w, h) in [(531.0, 900.0), (532.0, 900.0), (900.0, 377.0),
                       (900.0, 378.0), (1100.0, 780.0), (1353.5, 761.5),
                       (1920.0, 920.0)] {
            for scale in [0.75, 1.0, 1.42, 1.5, 2.0] {
                let view = Rect::from_min_size(pos2(37.0, 82.0), vec2(w, h));
                match super::super::super::fitted_sheet_unit(view, scale) {
                    None => {
                        declined += 1;
                        assert!(scale * 0.6 * ROW < MIN_HIT_TARGET_PX ||
                            w / 1100.0 * ROW < MIN_HIT_TARGET_PX ||
                            h / 780.0 * ROW < MIN_HIT_TARGET_PX);
                    }
                    Some(unit) => {
                        admitted += 1;
                        let p = sheet(view.width(), view.height(), unit)
                            .expect("caller accepted a complete command sheet");
                        let row = |i| {
                            let r = p.row(i, unit);
                            Rect::from_min_size(view.min + vec2(r.x, r.y), vec2(r.w, r.h))
                        };
                        let exit = row(MENU.len() - 1);
                        assert_eq!(MENU.last(), Some(&Command::Cancel));
                        assert!(view.contains_rect(exit), "entire Cancel target must fit");
                        assert!(p.row(7, unit).h >= MIN_HIT_TARGET_PX);
                        assert!((view.bottom() - exit.bottom()) >= 15.9 * unit,
                            "Cancel must leave a separate lower dismissal strip");
                        let prev = row(6);
                        assert!(exit.top() > prev.bottom());
                        for (main_bound, has_override) in [(false,false),(true,false),
                            (false,true),(true,true)] {
                            assert!(Command::Cancel.enabled(main_bound, has_override));
                            let at = exit.center();
                            let hits: Vec<_> = MENU.iter().enumerate()
                                .filter(|(i,c)| c.enabled(main_bound, has_override) &&
                                    row(*i).contains(at)).map(|(_,c)| *c).collect();
                            assert_eq!(hits, [Command::Cancel], "exit center cannot hit an edit");
                        }
                    }
                }
            }
        }
        assert!(admitted > 0 && declined > 0);
    }
}
