//! Reference-only settings disclosures. The content is projected from live host rows;
//! opening a group changes no preference, family state, or streaming configuration.
use super::{
    DOWNLOADS, FAMILY_READOUT, GAME_RECORDING, OVERLAY, REMOTE_READOUT, Row, act, action_row, bi,
    layout_wrapped, paint, steam_theme_nav::RailEntry, w,
};
use egui::{Align2, Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::icons;

#[derive(Clone, Copy, Debug)]
pub(super) struct Reference {
    pub unit: f32,
}

// Measured 1920x1080 gap1b pane: the cloud/compatibility heading stays
// above short content, whereas Store and Downloads scroll out with their rows.
pub(super) fn gap1b_cards(section: usize) -> bool {
    #[cfg(target_os = "linux")]
    if section == super::COMPATIBILITY { return true; }
    matches!(section, super::CLOUD_READOUT | super::STORE_SETTINGS | DOWNLOADS)
}

pub(super) fn heading_scrolls(section: usize) -> bool {
    matches!(section, FAMILY_READOUT | DOWNLOADS | super::STORE_SETTINGS)
}

#[test]
fn w196_gap1b_card_and_heading_scope_preserves_existing_pages() {
    #[cfg(target_os = "linux")]
    assert!(gap1b_cards(super::COMPATIBILITY));
    for section in [super::CLOUD_READOUT, super::STORE_SETTINGS, DOWNLOADS] {
        assert!(gap1b_cards(section));
    }
    for section in [super::SYSTEM, super::POWER, super::SETTINGS_HOME, FAMILY_READOUT] {
        assert!(!gap1b_cards(section));
    }
    assert!(heading_scrolls(super::STORE_SETTINGS));
    assert!(heading_scrolls(DOWNLOADS));
    assert!(heading_scrolls(FAMILY_READOUT));
    assert!(!heading_scrolls(super::CLOUD_READOUT));
    #[cfg(target_os = "linux")]
    assert!(!heading_scrolls(super::COMPATIBILITY));
}

/// Normalized dimensions of the native, local support disclosure; no captured textures.
/// The heading is outside the focus target. The compact button yields room to its label.
#[derive(Clone, Copy, Debug)]
struct RemoteHelpGeometry {
    heading_space: f32,
    row_h: f32,
    action_x: f32,
    action_w: f32,
    action_h: f32,
}

fn remote_help_geometry(width: f32, unit: f32) -> RemoteHelpGeometry {
    let pad = (23.0 * unit).min(width * 0.12);
    let action_w = (304.0 * unit).min((width - 2.0 * pad).max(0.0) * 0.42);
    RemoteHelpGeometry {
        heading_space: 103.0 * unit,
        row_h: 121.0 * unit,
        action_x: width - pad - action_w,
        action_w,
        action_h: 76.0 * unit,
    }
}

#[test]
fn w201_remote_help_matches_two_reference_states_and_scales() {
    for u in [0.75, 1.0, 1.5] {
        let m = remote_help_geometry(1357.0 * u, u);
        let y = (194.0 + 152.0 + 11.0) * u + m.heading_space;
        assert_eq!(y, 460.0 * u);
        assert_eq!(y + m.row_h, 581.0 * u);
        assert_eq!(510.0 * u + m.action_x, 1540.0 * u);
        assert_eq!(510.0 * u + m.action_x + m.action_w, 1844.0 * u);
        assert_eq!(m.action_h, 76.0 * u);
    }
    let narrow = remote_help_geometry(380.0, 1.0);
    assert!(narrow.action_x > 190.0 && narrow.action_x + narrow.action_w < 380.0);
}

impl Reference {
    pub fn detect(
        screen: Rect,
        view: Rect,
        scale: f32,
        ppp: f32,
        launcher_on_verified_odin: bool,
        accessible: impl FnOnce() -> bool,
    ) -> Option<Self> {
        let unit = screen.width() / 1920.0;
        // Use the full physical screen for aspect/density; view has already lost chrome.
        // Short-circuit before loading accessibility on other platforms/skins.
        if !launcher_on_verified_odin
            || !screen.is_finite()
            || !view.is_finite()
            || !view.is_positive()
            || !unit.is_finite()
            || unit <= 0.0
            || !scale.is_finite()
            || !ppp.is_finite()
            || ppp <= 0.0
            || screen.width() * ppp < 1280.0
            || (screen.height() / unit - 1080.0).abs() > 24.0
            || (scale / unit - 1.8).abs() > 0.12
            || (view.width() - screen.width()).abs() > 2.0 * unit
            || view.height() < 800.0 * unit
            || !accessible()
        {
            return None;
        }
        Some(Self { unit })
    }

    pub fn columns(self, view: Rect, pane: Rect) -> (f32, f32) {
        // 510..1867 within the full 1920-pixel reference. Respect the actual split.
        let x = (view.left() + 510.0 * self.unit).max(pane.left());
        (x, (view.right() - 53.0 * self.unit - x).max(1.0))
    }

    pub fn heading(self, p: &Painter, rect: Rect, text: &str, section: usize, scroll: f32) -> f32 {
        let u = self.unit;
        // Scrollable titles move with the body. Other pages retain
        // the heading band; scrolled cards and their hit targets are clipped below it.
        let y = rect.top() + 67.0 * u
            - if heading_scrolls(section) {
                scroll
            } else {
                0.0
            };
        paint::line(
            &p.with_clip_rect(rect.intersect(p.clip_rect())),
            pos2(rect.left(), y),
            Align2::LEFT_CENTER,
            text,
            w::font_bold(42.0 * u),
            Color32::WHITE,
            rect.width(),
        );
        rect.top() + 118.0 * u
    }

    /// The switch is a disabled illustration, not a hit target. Keep Aurora's actual
    /// unsupported status visible and reserve a separate width for it below the title.
    pub fn remote_status(self, p: &Painter, at: egui::Pos2, width: f32, status: &str) -> Rect {
        let u = self.unit;
        let pad = 24.0 * u;
        let text_color = Color32::from_rgb(184, 188, 191);
        let note = layout_wrapped(p, status, w::font(24.0 * u), text_color,
            (width - 2.0 * pad).max(1.0), 8);
        let h = (152.0 * u).max(69.0 * u + note.size().y + 20.0 * u);
        let r = Rect::from_min_size(at, vec2(width, h));
        if r.intersects(p.clip_rect()) {
            let p = p.with_clip_rect(r.intersect(p.clip_rect()));
            p.rect_filled(r, paint::radius(3.0 * u), Color32::from_rgb(35, 38, 46));
            let switch_center = pos2(r.right() - 64.0 * u, r.top() + 43.0 * u);
            let track = Rect::from_center_size(switch_center, vec2(74.0, 41.0) * u);
            paint::line(&p, pos2(r.left() + pad, switch_center.y), Align2::LEFT_CENTER,
                bi("Enable Remote Play", "启用远程畅玩"), w::font(30.0 * u), Color32::from_rgb(220, 222, 223),
                (track.left() - r.left() - 2.0 * pad).max(1.0));
            p.rect_filled(track, paint::radius(21.0 * u), Color32::from_rgb(68, 70, 77));
            // Deliberately dimmer than an operable Steam switch.
            p.circle_filled(pos2(track.left() + 20.5 * u, switch_center.y), 20.5 * u, Color32::from_gray(160));
            p.galley(at + vec2(pad, 69.0 * u), note, text_color);
        }
        r
    }

    pub fn remote_help_bounds(self, at: egui::Pos2, width: f32) -> (Rect, Rect) {
        let m = remote_help_geometry(width, self.unit);
        let row = Rect::from_min_size(at + vec2(0.0, m.heading_space), vec2(width, m.row_h));
        let button = Rect::from_center_size(pos2(row.left() + m.action_x + m.action_w * 0.5, row.center().y),
            vec2(m.action_w, m.action_h));
        (row, button)
    }

    pub fn paint_remote_help(self, p: &Painter, row: Rect, button: Rect, closed: bool, focused: bool) {
        let u = self.unit;
        let text = Color32::from_rgb(220, 222, 223);
        paint::line(p, pos2(row.left(), row.top() - 35.0 * u), Align2::LEFT_CENTER,
            bi("Learn more", "了解更多"), w::font(30.0 * u), text, row.width());
        if !row.intersects(p.clip_rect()) { return; }
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        p.rect_filled(row, paint::radius(3.0 * u), if focused {
            Color32::from_rgb(56, 58, 65)
        } else { Color32::from_rgb(35, 38, 46) });
        p.rect_filled(button, paint::radius(4.0 * u), if focused {
            Color32::WHITE
        } else { Color32::from_rgb(68, 70, 77) });
        paint::line(&p, pos2(row.left() + 24.0 * u, row.center().y), Align2::LEFT_CENTER,
            bi("Learn more about Remote Play", "了解更多有关远程畅玩的信息"), w::font(30.0 * u), text,
            (button.left() - row.left() - 48.0 * u).max(1.0));
        // This is a local disclosure, not an external Steam FAQ or a streaming control.
        let caption = if closed { bi("View details", "查看支持说明") } else { bi("Hide details", "收起支持说明") };
        paint::line(&p, button.center(), Align2::CENTER_CENTER, caption, w::font_medium(29.0 * u),
            if focused { Color32::from_rgb(26, 28, 33) } else { text }, (button.width() - 12.0 * u).max(1.0));
    }

    pub fn paint_group(self, p: &Painter, rect: Rect, label: &str, collapsed: bool, focus: bool) {
        let u = self.unit;
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        if focus {
            p.rect_filled(rect, paint::radius(5.0 * u), Color32::from_rgb(60, 64, 70));
        }
        let c = if focus {
            Color32::WHITE
        } else {
            Color32::from_rgb(184, 188, 191)
        };
        let left = rect.left() + 20.0 * u;
        paint::line(
            &p,
            pos2(left, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_medium(29.0 * u),
            c,
            (rect.width() - 110.0 * u).max(1.0),
        );
        p.text(
            pos2(rect.right() - 38.0 * u, rect.center().y),
            Align2::CENTER_CENTER,
            if collapsed {
                icons::CARET_RIGHT
            } else {
                icons::CARET_DOWN
            },
            w::font(24.0 * u),
            c,
        );
    }

    pub fn paint_radio(self, p: &Painter, rect: Rect, label: &str, selected: bool, focus: bool) {
        let u = self.unit;
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let center = pos2(rect.left() + 60.0 * u, rect.center().y);
        p.circle_stroke(
            center,
            19.0 * u,
            Stroke::new(
                3.5 * u,
                if selected || focus {
                    Color32::from_rgb(220, 222, 223)
                } else {
                    Color32::from_rgb(103, 112, 123)
                },
            ),
        );
        if selected {
            p.circle_filled(center, 14.0 * u, Color32::from_rgb(26, 159, 255));
        }
        paint::line(
            &p,
            pos2(rect.left() + 122.0 * u, center.y),
            Align2::LEFT_CENTER,
            label,
            w::font(30.0 * u),
            if focus {
                Color32::WHITE
            } else {
                Color32::from_rgb(184, 188, 191)
            },
            (rect.width() - 160.0 * u).max(1.0),
        );
    }

    /// Full-width accent wash on the recorder's own storage/status notice. A
    /// small analytic mesh follows the live card, including while it scrolls.
    fn notice_mesh(rect: Rect) -> egui::Mesh {
        const C: u32 = 6;
        const R: u32 = 4;
        let mut mesh = egui::Mesh::default();
        for j in 0..=R {
            for i in 0..=C {
                let x = i as f32 / C as f32;
                let y = j as f32 / R as f32;
                let weight = (1.0
                    - (((x - 0.12) * 1.2).powi(2) + ((y + 0.05) * 0.88).powi(2)).sqrt())
                .clamp(0.0, 1.0);
                let color = |floor, lift| (floor + lift * weight) as u8;
                mesh.colored_vertex(
                    rect.min + vec2(rect.width() * x, rect.height() * y),
                    Color32::from_rgb(color(17.0, 25.0), color(24.0, 32.0), color(31.0, 39.0)),
                );
                if j < R && i < C {
                    let a = j * (C + 1) + i;
                    mesh.add_triangle(a, a + 1, a + C + 1);
                    mesh.add_triangle(a + 1, a + C + 2, a + C + 1);
                }
            }
        }
        mesh
    }

    /// Measure and paint from the same galleys, never a frame index or captured texture.
    pub fn readout(
        self,
        p: &Painter,
        at: egui::Pos2,
        width: f32,
        label: &str,
        value: &str,
        member: bool,
        recording_notice: bool,
        focused: bool,
    ) -> Rect {
        let u = self.unit;
        let left = if member { 202.0 } else { 34.0 } * u;
        let room = (width - left - 34.0 * u).max(1.0);
        let ink = if focused {
            Color32::WHITE
        } else if recording_notice {
            Color32::from_rgb(145, 191, 223)
        } else {
            Color32::from_rgb(220, 222, 223)
        };
        let dim = if recording_notice {
            Color32::from_rgb(134, 177, 206)
        } else {
            Color32::from_rgb(159, 169, 180)
        };
        let a = layout_wrapped(p, label, w::font_medium(30.0 * u), ink, room, 3);
        let b = layout_wrapped(p, value, w::font(25.0 * u), dim, room, 8);
        let stack = a.size().y + 5.0 * u + b.size().y;
        let h = (stack + 44.0 * u).max(if member { 204.0 } else { 120.0 } * u);
        let rect = Rect::from_min_size(at, vec2(width, h));
        if rect.intersects(p.clip_rect()) {
            let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
            let fill = if focused {
                Color32::from_rgb(60, 64, 70)
            } else if recording_notice {
                Color32::from_rgb(24, 37, 48)
            } else if member {
                Color32::from_rgb(60, 62, 66)
            } else {
                Color32::from_rgb(35, 38, 46)
            };
            p.rect_filled(rect, paint::radius(5.0 * u), fill);
            if recording_notice && !focused {
                let interior = rect.shrink(2.0 * u);
                if interior.is_positive() {
                    p.add(egui::Shape::mesh(Self::notice_mesh(interior)));
                }
            }
            if recording_notice || focused {
                let stroke = if focused {
                    Color32::from_gray(180)
                } else {
                    Color32::from_rgb(66, 104, 133)
                };
                p.rect_stroke(
                    rect,
                    paint::radius(5.0 * u),
                    Stroke::new(2.0 * u, stroke),
                    StrokeKind::Inside,
                );
            }
            if member {
                // Verified rows disclose roles, not avatar URLs, presence or account IDs.
                let tile = Rect::from_center_size(
                    pos2(at.x + 103.0 * u, rect.center().y),
                    vec2(138.0, 138.0) * u,
                );
                p.rect_filled(tile, paint::radius(4.0 * u), Color32::from_rgb(45, 48, 54));
                p.text(
                    tile.center(),
                    Align2::CENTER_CENTER,
                    icons::USER,
                    w::font(61.0 * u),
                    dim,
                );
            }
            let x = at.x + left;
            let y = rect.center().y - stack * 0.5;
            p.galley(pos2(x, y + a.size().y + 5.0 * u), b, dim);
            p.galley(pos2(x, y), a, ink);
        }
        rect
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Group {
    Family,
    Recording,
    InGame,
    Remote,
}
impl Group {
    pub fn for_section(section: usize) -> Option<Self> {
        match section {
            FAMILY_READOUT => Some(Self::Family),
            GAME_RECORDING => Some(Self::Recording),
            OVERLAY => Some(Self::InGame),
            REMOTE_READOUT => Some(Self::Remote),
            _ => None,
        }
    }
    /// Stored bits record whether the user toggled a group. Only the Remote
    /// support answer starts closed, like the initial official help row.
    pub fn is_closed(self, toggled: bool) -> bool {
        toggled != (self == Self::Remote)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Family => "family-readouts",
            Self::Recording => "rec-local-options",
            Self::InGame => "ov-performance-options",
            Self::Remote => "remote-support-details",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Family => bi("Family information", "家庭资料"),
            Self::Recording => bi("Local recording options", "本地录制选项"),
            Self::InGame => bi("Performance display", "性能显示"),
            Self::Remote => bi("More information", "更多信息"),
        }
    }
    fn contains(self, index: usize, row: &Row) -> bool {
        match (self, row) {
            (Self::Family, Row::Info { .. }) => true,
            (Self::Remote, Row::Info { .. }) => index > 0,
            (Self::Recording, Row::Choice { key, .. }) => matches!(
                key.as_str(),
                "rec-buffer-min" | "rec-quality" | "rec-max-storage"
            ),
            (Self::InGame, Row::Choice { key, .. } | Row::Toggle { key, .. }) => {
                matches!(key.as_str(), "ov-fps" | "ov-fps-hc")
            }
            _ => false,
        }
    }
    pub fn project(self, rows: Vec<Row>, closed: bool) -> Vec<Row> {
        let mut out = Vec::with_capacity(rows.len() + 1);
        let mut added = false;
        for (i, row) in rows.into_iter().enumerate() {
            if self.contains(i, &row) {
                if !added {
                    out.push(action_row(
                        self.key(),
                        if closed {
                            icons::CARET_RIGHT
                        } else {
                            icons::CARET_DOWN
                        },
                        self.title(),
                        act(move |bp, _, _| {
                            let state = &mut bp.settings.gap1a_fold_toggled[self as usize];
                            *state = !*state;
                        }),
                    ));
                    added = true;
                }
                if closed {
                    continue;
                }
            }
            out.push(row);
        }
        out
    }
}

/// The read-only launcher destinations and disclosure rows are semantic, not
/// properties of a particular density, font size or screen aspect. Never opt
/// other desktop/overlay sessions into this standalone handset fallback.
pub(super) fn has_semantic_rows(reference: bool, steam_launcher: bool, standalone_arm: bool) -> bool {
    steam_launcher && (reference || standalone_arm)
}

#[test]
fn w200_gap1a_same_semantics_without_reference_geometry() {
    for reference in [false, true] {
        for launcher in [false, true] {
            for standalone in [false, true] {
                let live = has_semantic_rows(reference, launcher, standalone);
                assert_eq!(live, launcher && (reference || standalone));
                let slot = reference_slot(RailEntry::Unavailable("Remote Play", ""), live);
                assert_eq!(matches!(slot, RailEntry::Live(REMOTE_READOUT)), live);
            }
        }
    }
    assert!(remote_rows().iter().all(|r| matches!(r, Row::Info { .. })));
}

pub(super) fn reference_slot(entry: RailEntry, enabled: bool) -> RailEntry {
    if enabled && matches!(entry, RailEntry::Unavailable("Remote Play", _)) {
        RailEntry::Live(REMOTE_READOUT)
    } else {
        entry
    }
}

pub(super) fn remote_rows() -> Vec<Row> {
    use super::super::remote_play;
    vec![
        Row::Info {
            label: remote_play::SETTINGS_TITLE.into(),
            value: remote_play::SETTINGS_SHORT_STATUS.into(),
        },
        Row::Info {
            label: bi("Streaming support", "串流支持").into(),
            value: remote_play::SETTINGS_DETAIL.into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide() -> Rect {
        Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))
    }
    fn body() -> Rect {
        Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1003.0))
    }

    #[test]
    fn w194_gap1a_gate_rejects_zoom_contrast_compact_unverified_and_nonfinite() {
        let rect = wide();
        assert!(Reference::detect(rect, body(), 1.8, 1.0, true, || true).is_some());
        assert!(
            Reference::detect(rect, body(), 1.8, 1.0, false, || panic!(
                "unexpected settings read"
            ))
            .is_none()
        );
        assert!(Reference::detect(rect, body(), 1.8, 1.0, true, || false).is_none());
        for (screen, view, scale, ppp) in [
            (rect, body(), 2.2, 1.0),
            (rect, body(), f32::NAN, 1.0),
            (rect, body(), 1.8, f32::NAN),
            (rect, body(), 1.8, 0.5),
            (
                Rect::from_min_size(rect.min, vec2(1920.0, 1200.0)),
                body(),
                1.8,
                1.0,
            ),
            (
                rect,
                Rect::from_min_size(rect.min, vec2(600.0, 600.0)),
                1.8,
                1.0,
            ),
        ] {
            assert!(Reference::detect(screen, view, scale, ppp, true, || true).is_none());
        }
    }

    #[test]
    fn w194_gap1a_remote_slot_is_conditional_and_has_no_streaming_action() {
        let off = RailEntry::Unavailable("Remote Play", "远程畅玩");
        assert_eq!(reference_slot(off, false), off);
        assert_eq!(reference_slot(off, true), RailEntry::Live(REMOTE_READOUT));
        let other = RailEntry::Unavailable("Music", "音乐");
        assert_eq!(reference_slot(other, true), other);
        assert!(remote_rows().iter().all(|r| matches!(r, Row::Info { .. })));
        let open = Group::Remote.project(remote_rows(), false);
        let closed = Group::Remote.project(remote_rows(), true);
        assert!(
            matches!(&open[..], [Row::Info { .. }, Row::Button { key, .. }, Row::Info { .. }] if key == Group::Remote.key())
        );
        assert!(matches!(
            &closed[..],
            [Row::Info { .. }, Row::Button { .. }]
        ));
    }

    #[test]
    fn w201_remote_support_starts_closed_only_local_information_can_expand() {
        assert!(Group::Remote.is_closed(false));
        assert!(!Group::Remote.is_closed(true));
        for other in [Group::Family, Group::Recording, Group::InGame] {
            assert!(!other.is_closed(false));
            assert!(other.is_closed(true));
        }
        let projected = Group::Remote.project(remote_rows(), Group::Remote.is_closed(false));
        assert!(matches!(projected.as_slice(), [Row::Info { value, .. }, Row::Button { key, .. }]
            if value.as_str() == super::super::super::remote_play::SETTINGS_SHORT_STATUS && key == Group::Remote.key()));
        assert!(matches!(Group::Remote.project(remote_rows(), Group::Remote.is_closed(true)).as_slice(),
            [Row::Info { .. }, Row::Button { .. }, Row::Info { .. }]));
    }

    #[test]
    fn w194_gap1a_fold_partitions_keep_existing_controls_and_unavailable_status() {
        use super::super::{choice, step_act};
        let field = |key: &str| {
            choice(
                key,
                "label",
                "note",
                "value".into(),
                false,
                false,
                step_act(|_, _, _, _| {}),
            )
        };
        let rows = || {
            vec![
                Row::Info {
                    label: "Recording".into(),
                    value: "Unavailable".into(),
                },
                field("rec-mode"),
                field("rec-buffer-min"),
                field("rec-quality"),
                field("rec-max-storage"),
            ]
        };
        let open = Group::Recording.project(rows(), false);
        let closed = Group::Recording.project(rows(), true);
        assert!(
            matches!(open.as_slice(), [Row::Info { .. }, Row::Choice { key: mode, .. },
            Row::Button { key: fold, .. }, Row::Choice { key: a, .. }, Row::Choice { key: b, .. },
            Row::Choice { key: c, .. }] if mode == "rec-mode" && fold == Group::Recording.key()
                && a == "rec-buffer-min" && b == "rec-quality" && c == "rec-max-storage")
        );
        assert!(
            matches!(closed.as_slice(), [Row::Info { .. }, Row::Choice { key, .. }, Row::Button { .. }] if key == "rec-mode")
        );
        let b = |key: &str| action_row(key, icons::INFO, "Action", act(|_, _, _| {}));
        let overlay = Group::InGame.project(
            vec![b("ov-enabled"), field("ov-fps"), b("ov-preview")],
            true,
        );
        assert!(
            matches!(overlay.as_slice(), [Row::Button{key:a,..},Row::Button{key:b,..},Row::Button{key:c,..}]
            if a=="ov-enabled" && b==Group::InGame.key() && c=="ov-preview")
        );
        let family = Group::Family.project(
            vec![
                b("family-manage"),
                Row::Info {
                    label: "Data".into(),
                    value: "Not verified".into(),
                },
            ],
            true,
        );
        assert!(
            matches!(family.as_slice(), [Row::Button{key:a,..},Row::Button{key:b,..}] if a=="family-manage" && b==Group::Family.key())
        );
        assert!(Group::Family.project(vec![], true).is_empty());
    }

    #[test]
    fn w194_gap1a_recording_gradient_covers_the_actual_card_and_moves_with_it() {
        let r = Rect::from_min_size(pos2(140.0, 550.0), vec2(920.0, 127.0));
        let shifted = vec2(0.0, -157.0);
        let a = Reference::notice_mesh(r);
        let b = Reference::notice_mesh(r.translate(shifted));
        assert_eq!(a.vertices.first().unwrap().pos, r.min);
        assert_eq!(a.vertices.last().unwrap().pos, r.max);
        assert_ne!(a.vertices[0].color, a.vertices.last().unwrap().color);
        assert_eq!(a.indices.len(), 6 * 4 * 6);
        for (v, w) in a.vertices.iter().zip(&b.vertices) {
            assert!((w.pos - v.pos - shifted).length() < 0.001 && w.color == v.color);
        }
    }

    #[test]
    fn w194_gap1a_header_scrolls_with_family_only_and_rows_keep_measured_bounds() {
        let style = Reference { unit: 1.0 };
        let view = body();
        let (x, width) = style.columns(view, Rect::from_min_max(pos2(430.0, 76.0), view.max));
        assert_eq!((x, x + width), (510.0, 1867.0));
        let ctx = egui::Context::default();
        let capture = |section, scroll| {
            let mut frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(wide()),
                    ..Default::default()
                },
                |ui| {
                    let rect =
                        Rect::from_min_max(pos2(x, view.top()), pos2(x + width, view.bottom()));
                    assert_eq!(
                        style.heading(ui.painter(), rect, "A title", section, scroll),
                        194.0
                    );
                    let row = style.readout(
                        ui.painter(),
                        pos2(x, 194.0),
                        width,
                        "Member",
                        "Role",
                        true,
                        false,
                        false,
                    );
                    assert!(row.height() >= 204.0 && row.right() == rect.right());
                    style.paint_radio(
                        ui.painter(),
                        row.translate(vec2(0.0, row.height())),
                        "Manual",
                        true,
                        false,
                    );
                },
            );
            frame.textures_delta.clear();
            frame
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == "A title" => Some(t.pos.y),
                    _ => None,
                })
                .expect("native title galley")
        };
        let start = capture(FAMILY_READOUT, 0.0);
        let store = capture(super::super::STORE_SETTINGS, 0.0);
        assert!((capture(super::super::STORE_SETTINGS, 25.0) - (store - 25.0)).abs() < 0.01);
        assert!((capture(FAMILY_READOUT, 25.0) - (start - 25.0)).abs() < 0.01);
        assert!((capture(DOWNLOADS, 25.0) - (start - 25.0)).abs() < 0.01);
        for section in [GAME_RECORDING, OVERLAY, REMOTE_READOUT] {
            assert!((capture(section, 25.0) - start).abs() < 0.01);
        }
    }
}
