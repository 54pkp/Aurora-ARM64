//! Reference-only settings disclosures. The content is projected from live host rows;
//! opening a group changes no preference, family state, or streaming configuration.
use super::{
    DOWNLOADS, FAMILY_READOUT, GAME_RECORDING, OVERLAY, REMOTE_READOUT, Row, act, action_row,
    layout_wrapped, paint, steam_theme_nav::RailEntry, w,
};
use egui::{Align2, Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::t;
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

/// qa-dsh46: deep captures show titles leaving the right pane on these
/// launcher routes. Storage deliberately retains the title at CSS y=64
/// throughout all 16 intermediate captures; short/unmeasured routes keep
/// their earlier policy.
pub(super) fn heading_scrolls(section: usize) -> bool {
    matches!(section, FAMILY_READOUT | DOWNLOADS | super::STORE_SETTINGS
        | super::SYSTEM | super::INTERNET | super::DISPLAY | super::POWER
        | super::KEYBOARD | super::APPEARANCE | super::ACCESSIBILITY
        | super::NOTIFICATIONS | super::FRIENDS_CHAT)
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
    // qa-dsh46 deep scroll: no duplicate/floating heading in any of these.
    for section in [super::SYSTEM, super::INTERNET, super::DISPLAY, super::POWER,
        super::KEYBOARD, super::APPEARANCE, super::ACCESSIBILITY,
        super::NOTIFICATIONS, super::FRIENDS_CHAT] {
        assert!(heading_scrolls(section));
    }
    assert!(!heading_scrolls(super::STORAGE));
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
        steam_game_mode_launcher: bool,
        accessible: impl FnOnce() -> bool,
    ) -> Option<Self> {
        // Screen and view only determine how much space is available. They
        // never identify a particular handheld, aspect ratio or display density.
        if !steam_game_mode_launcher || !ppp.is_finite() || ppp <= 0.0 {
            return None;
        }
        let unit = super::launcher_settings_unit(screen, view, scale)?;
        accessible().then_some(Self { unit })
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

    /// Unsupported streaming is a disclosure, not an Off preference.
    /// Measure both text blocks at the card's full available width; there is
    /// no switch illustration, control affordance or reserved hit region.
    pub fn remote_status(self, p: &Painter, at: egui::Pos2, width: f32, status: &str) -> Rect {
        let u = self.unit;
        let pad = (24.0 * u).min(width * 0.2);
        let room = (width - 2.0 * pad).max(1.0);
        let title_color = Color32::from_rgb(220, 222, 223);
        let text_color = Color32::from_rgb(184, 188, 191);
        let title = p.layout(t!("Remote Play").to_owned(), w::font(30.0 * u), title_color, room);
        let note = p.layout(status.to_owned(), w::font(24.0 * u), text_color, room);
        let note_y = 24.0 * u + title.size().y + 8.0 * u;
        let h = (152.0 * u).max(note_y + note.size().y + 20.0 * u);
        let r = Rect::from_min_size(at, vec2(width, h));
        if r.intersects(p.clip_rect()) {
            let p = p.with_clip_rect(r.intersect(p.clip_rect()));
            p.rect_filled(r, paint::radius(3.0 * u), Color32::from_rgb(35, 38, 46));
            p.galley(at + vec2(pad, 24.0 * u), title, title_color);
            p.galley(at + vec2(pad, note_y), note, text_color);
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
            t!("Learn more"), w::font(30.0 * u), text, row.width());
        if !row.intersects(p.clip_rect()) { return; }
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        p.rect_filled(row, paint::radius(3.0 * u), if focused {
            Color32::from_rgb(56, 58, 65)
        } else { Color32::from_rgb(35, 38, 46) });
        p.rect_filled(button, paint::radius(4.0 * u), if focused {
            Color32::WHITE
        } else { Color32::from_rgb(68, 70, 77) });
        paint::line(&p, pos2(row.left() + 24.0 * u, row.center().y), Align2::LEFT_CENTER,
            t!("Learn more about Remote Play"), w::font(30.0 * u), text,
            (button.left() - row.left() - 48.0 * u).max(1.0));
        // This is a local disclosure, not an external Steam FAQ or a streaming control.
        let caption = if closed { t!("View details") } else { t!("Hide details") };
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
        self.readout_impl(p, at, width, label, value, member, recording_notice, focused, false)
    }

    /// Only the bounded, verified Family readout needs full names and
    /// multiline copy reasons. Other settings keep their existing caps.
    pub(super) fn family_readout(self, p: &Painter, at: egui::Pos2, width: f32,
        label: &str, value: &str, member: bool, focused: bool) -> Rect {
        self.readout_impl(p, at, width, label, value, member, false, focused, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn readout_impl(self, p: &Painter, at: egui::Pos2, width: f32, label: &str,
        value: &str, member: bool, recording_notice: bool, focused: bool, family: bool) -> Rect {
        let u = self.unit;
        let (left, trailing, tile) = if family {
            family_readout_columns(width, u, member)
        } else {
            (if member { 202.0 } else { 34.0 } * u, 34.0 * u,
                member.then_some((103.0 * u, 138.0 * u)))
        };
        let room = (width - left - trailing).max(1.0);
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
        let family_text = |text: &str, font: egui::FontId, color: Color32| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, room);
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let a = if family { family_text(label, w::font_medium(30.0 * u), ink) }
            else { layout_wrapped(p, label, w::font_medium(30.0 * u), ink, room, 3) };
        let b = if family { family_text(value, w::font(25.0 * u), dim) }
            else { layout_wrapped(p, value, w::font(25.0 * u), dim, room, 8) };
        let stack = a.size().y + 5.0 * u + b.size().y;
        let minimum = if family {
            tile.map_or(120.0 * u, |(_, edge)| (edge + 66.0 * u).max(120.0 * u))
        } else { (if member { 204.0 } else { 120.0 }) * u };
        let h = (stack + 44.0 * u).max(minimum);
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
            if let Some((center, edge)) = tile {
                // Decorative generic tile only, never an avatar URL or
                // identity grant. Narrow Family panes give room to readout.
                let tile = Rect::from_center_size(
                    pos2(at.x + center, rect.center().y), vec2(edge, edge),
                );
                p.rect_filled(tile, paint::radius(4.0 * u), Color32::from_rgb(45, 48, 54));
                let icon = if family && edge < 138.0 * u { (edge * 0.44).min(61.0 * u) } else { 61.0 * u };
                p.text(tile.center(), Align2::CENTER_CENTER, icons::USER, w::font(icon), dim);
            }
            let x = at.x + left;
            let y = rect.center().y - stack * 0.5;
            p.galley(pos2(x, y + a.size().y + 5.0 * u), b, dim);
            p.galley(pos2(x, y), a, ink);
        }
        rect
    }
}

// Retain the official large generic member tile at ordinary widths;
/// only narrow Family columns trade decorative space for readable content.
fn family_readout_columns(width: f32, scale: f32, member: bool) -> (f32, f32, Option<(f32, f32)>) {
    let pad = (34.0 * scale).min(width * 0.08);
    if !member { return (pad, pad, None); }
    if width - 236.0 * scale >= 160.0 * scale {
        return (202.0 * scale, 34.0 * scale, Some((103.0 * scale, 138.0 * scale)));
    }
    if width < 200.0 * scale { return (pad, pad, None); }
    let edge = (100.0 * scale).min(width * 0.18);
    let left = pad + edge + (12.0 * scale).min(width * 0.05);
    (left, pad, Some((pad + edge * 0.5, edge)))
}

// The live download row owns two independent measured text blocks. Unlike
// generic disclosures, neither block may erase observed metrics by line caps.
// Callers use this exact height for paint, focus, clipping and reveal.
pub(super) struct QueueReadoutLayout {
    pub(super) rect: Rect,
    title: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    inset: f32,
    gap: f32,
}

impl QueueReadoutLayout {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn measure(
        p: &Painter, at: egui::Pos2, width: f32, label: &str, value: &str,
        label_font: egui::FontId, value_font: egui::FontId,
        inset: f32, vertical: f32, gap: f32, minimum: f32,
    ) -> Self {
        let inset = inset.min(width * 0.20);
        let room = (width - 2.0 * inset).max(1.0);
        let title = layout_wrapped(p, label, label_font, Color32::PLACEHOLDER, room, usize::MAX);
        let value = layout_wrapped(p, value, value_font, Color32::PLACEHOLDER, room, usize::MAX);
        let h = (title.size().y + gap + value.size().y + 2.0 * vertical).max(minimum);
        Self { rect: Rect::from_min_size(at, vec2(width, h)), title, value, inset, gap }
    }

    pub(super) fn paint(&self, p: &Painter, ink: Color32, dim: Color32) {
        let p = p.with_clip_rect(self.rect.intersect(p.clip_rect()));
        let x = self.rect.left() + self.inset;
        let stack = self.title.size().y + self.gap + self.value.size().y;
        let y = self.rect.center().y - stack * 0.5;
        p.galley(pos2(x, y), self.title.clone(), ink);
        p.galley(pos2(x, y + self.title.size().y + self.gap), self.value.clone(), dim);
    }
}

#[test]
fn w50_queue_readout_two_measured_blocks_include_each_observed_line() {
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for scale in [1.0, 1.25, 1.5] {
            for width in [180.0, 500.0] {
                let layout = QueueReadoutLayout::measure(ui.painter(), pos2(12.0, 24.0), width,
                    "#41 | An extensive localized title for the exact current application",
                    "Downloading
25 / 100
Network 1 MiB/s
Disk 17 MiB/s
42 minutes left
An unusually long separately observed phase",
                    egui::FontId::proportional(16.0 * scale), egui::FontId::proportional(12.0 * scale),
                    12.0 * scale, 10.0 * scale, 4.0 * scale, 48.0 * scale);
                assert!(layout.value.rows.len() >= 6);
                assert!(layout.rect.height() >= layout.title.size().y + layout.gap + layout.value.size().y);
                assert!(layout.title.size().x <= width);
                assert!(layout.value.size().x <= width);
                layout.paint(ui.painter(), Color32::WHITE, Color32::LIGHT_GRAY);
                let following = layout.rect.bottom() + 6.0 * scale;
                assert!(following > layout.rect.bottom());
            }
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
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
            Self::Family => t!("Family information"),
            Self::Recording => t!("Local recording options"),
            Self::InGame => t!("Performance display"),
            Self::Remote => t!("More information"),
        }
    }
    fn contains(self, index: usize, row: &Row) -> bool {
        match (self, row) {
            (Self::Family, Row::Info { .. }) => true,
            (Self::Remote, Row::Info { .. }) => index > 0,
            (Self::Remote, Row::Button { key, .. }) => key == REMOTE_FAQ_KEY,
            (Self::Recording, Row::Choice { key, .. }) => matches!(
                key.as_str(),
                "rec-buffer-min" | "rec-max-height" | "rec-quality" | "rec-max-storage"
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

/// Semantic destinations belong to every Steam Game Mode launcher, independently
/// of aspect ratio, density or device. The overlay and Aurora Default keep the legacy rail.
pub(super) fn has_semantic_rows(steam_skin: bool, launcher: bool) -> bool {
    steam_skin && launcher
}

#[test]
fn w200_gap1a_same_semantics_without_reference_geometry() {
    for (steam_skin, launcher, live) in [
        (true, true, true), (true, false, false), (false, true, false), (false, false, false),
    ] {
        assert_eq!(has_semantic_rows(steam_skin, launcher), live);
        let slot = reference_slot(RailEntry::Unavailable("Remote Play"), live);
        assert_eq!(matches!(slot, RailEntry::Live(REMOTE_READOUT)), live);
    }
    assert!(remote_status_rows().iter().all(|r| matches!(r, Row::Info { .. })));
}

pub(super) fn reference_slot(entry: RailEntry, enabled: bool) -> RailEntry {
    if enabled && matches!(entry, RailEntry::Unavailable("Remote Play")) {
        RailEntry::Live(REMOTE_READOUT)
    } else {
        entry
    }
}

const REMOTE_FAQ_KEY: &str = "remote-support-faq";

fn remote_faq_target(standalone_arm: bool, browser_blocked: bool) -> Option<&'static str> {
    // Valve's Remote Play Settings FAQ is a fixed public help URL. It is
    // unrelated to enablement, invitations, pairing or starting Steam.
    (!standalone_arm && !browser_blocked)
        .then_some("https://help.steampowered.com/faqs/view/0689-74B8-92AC-10F2")
}

fn remote_faq_browser_target() -> Option<&'static str> {
    remote_faq_target(client::STANDALONE_ARM, crate::links::external_browser_blocked_in_session())
}

pub(super) fn remote_rows() -> Vec<Row> {
    let mut rows = remote_status_rows();
    if remote_faq_browser_target().is_some() {
        rows.push(action_row(REMOTE_FAQ_KEY, icons::QUESTION, t!("View FAQ"),
            act(|bp, f, ctx| {
                if !bp.active || !bp.is_steam_skin() || bp.in_game()
                    || !matches!(bp.page(), super::Page::Settings)
                    || bp.settings.section != REMOTE_READOUT
                    || Group::Remote.is_closed(bp.settings.gap1a_fold_toggled[Group::Remote as usize])
                    || f.app.demo || f.app.exiting || f.app.overlay.is_visible()
                {
                    return;
                }
                if let Some(url) = remote_faq_browser_target() {
                    // Explicit user action only. The support handoff validates
                    // the host and owns errors; a queued opener is not success.
                    crate::links::open_support(ctx, url);
                } else {
                    f.actions.push(super::Action::Toast(t!("Not available in Aurora").into()));
                }
            })));
    }
    rows
}

fn remote_status_rows() -> Vec<Row> {
    use super::super::remote_play;
    vec![
        Row::Info {
            label: remote_play::settings_title().into(),
            value: remote_play::settings_short_status().into(),
        },
        Row::Info {
            label: t!("Streaming support").into(),
            value: remote_play::settings_detail().into(),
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
    fn w194_gap1a_gate_supports_responsive_steam_layout_and_respects_accessibility() {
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
            (rect, body(), f32::NAN, 1.0),
            (rect, body(), 1.8, f32::NAN),
            (rect, body(), 1.8, 0.0),
            (rect, Rect::NOTHING, 1.8, 1.0),
        ] {
            assert!(Reference::detect(screen, view, scale, ppp, true, || panic!("invalid geometry")).is_none());
        }
        for (screen, view, scale, ppp) in [
            (rect, body(), 2.2, 1.0),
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
            assert!(Reference::detect(screen, view, scale, ppp, true, || true).is_some());
        }
    }

    #[test]
    fn w194_gap1a_remote_slot_is_conditional_and_has_no_streaming_action() {
        let off = RailEntry::Unavailable("Remote Play");
        assert_eq!(reference_slot(off, false), off);
        assert_eq!(reference_slot(off, true), RailEntry::Live(REMOTE_READOUT));
        let other = RailEntry::Unavailable("Music");
        assert_eq!(reference_slot(other, true), other);
        assert!(remote_status_rows().iter().all(|r| matches!(r, Row::Info { .. })));
        let open = Group::Remote.project(remote_status_rows(), false);
        let closed = Group::Remote.project(remote_status_rows(), true);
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
        let projected = Group::Remote.project(remote_status_rows(), Group::Remote.is_closed(false));
        assert!(matches!(projected.as_slice(), [Row::Info { value, .. }, Row::Button { key, .. }]
            if value.as_str() == super::super::super::remote_play::settings_short_status() && key == Group::Remote.key()));
        assert!(matches!(Group::Remote.project(remote_status_rows(), Group::Remote.is_closed(true)).as_slice(),
            [Row::Info { .. }, Row::Button { .. }, Row::Info { .. }]));
    }

    #[test]
    fn m55g_remote_faq_is_fixed_and_only_exposed_inside_open_details() {
        for (standalone_arm, browser_blocked) in [(true, false), (false, true), (true, true)] {
            assert_eq!(remote_faq_target(standalone_arm, browser_blocked), None);
        }
        assert_eq!(remote_faq_target(false, false),
            Some("https://help.steampowered.com/faqs/view/0689-74B8-92AC-10F2"));
        let rows = || {
            let mut rows = remote_status_rows();
            rows.push(action_row(REMOTE_FAQ_KEY, icons::QUESTION, "FAQ", act(|_, _, _| {})));
            rows
        };
        let faq_count = |rows: &[Row]| rows.iter()
            .filter(|row| matches!(row, Row::Button { key, .. } if key == REMOTE_FAQ_KEY)).count();
        for toggled in [false, true, false] {
            let rows = Group::Remote.project(rows(), Group::Remote.is_closed(toggled));
            assert_eq!(faq_count(&rows), usize::from(toggled));
            assert!(matches!(rows.first(), Some(Row::Info { .. })));
            assert!(matches!(rows.get(1), Some(Row::Button { key, .. }) if key == Group::Remote.key()));
            assert!(!rows.iter().any(|row| matches!(row, Row::Toggle { .. } | Row::Choice { .. })));
        }
    }

    #[test]
    fn w52_remote_status_is_a_measured_explanation_without_a_switch() {
        let ctx = egui::Context::default();
        let status = "Local feature tags are not a streaming capability. This explanation keeps the actual unsupported state visible at every width.";
        let title = t!("Remote Play");
        for unit in [0.85, 1.0, 1.25, 1.42, 1.5] {
            for width in [220.0, 440.0, 980.0] {
                let mut card = Rect::NOTHING;
                let mut frame = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(wide()), ..Default::default() },
                    |ui| {
                        card = Reference { unit }.remote_status(ui.painter(), pos2(60.0, 80.0), width, status);
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut frame);

                let text_bounds = |expected: &str| frame.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == expected =>
                        Some(Rect::from_min_size(t.pos, t.galley.size())),
                    _ => None,
                });
                assert_eq!(card.width(), width);
                let title_rect = text_bounds(title).expect("explanation title");
                let note_rect = text_bounds(status).expect("complete explanation");
                assert!(title_rect.bottom() <= note_rect.top());
                for rect in [title_rect, note_rect] {
                    assert!(rect.left() >= card.left() && rect.right() <= card.right() + 0.5);
                    assert!(rect.top() >= card.top() && rect.bottom() <= card.bottom() + 0.5);
                }
                assert!(frame.shapes.iter().all(|shape| match &shape.shape {
                    egui::Shape::Circle(circle) => !card.contains(circle.center),
                    egui::Shape::Rect(rect) =>
                        rect.fill != Color32::from_rgb(68, 70, 77)
                        || !card.contains(rect.rect.center()),
                    _ => true,
                }), "no simulated switch inside explanation card");
            }
        }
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
                field("rec-max-height"),
                field("rec-quality"),
                field("rec-max-storage"),
            ]
        };
        let open = Group::Recording.project(rows(), false);
        let closed = Group::Recording.project(rows(), true);
        assert!(
            matches!(open.as_slice(), [Row::Info { .. }, Row::Choice { key: mode, .. },
            Row::Button { key: fold, .. }, Row::Choice { key: a, .. }, Row::Choice { key: height, .. },
            Row::Choice { key: b, .. }, Row::Choice { key: c, .. }] if mode == "rec-mode" && fold == Group::Recording.key()
                && a == "rec-buffer-min" && height == "rec-max-height" && b == "rec-quality" && c == "rec-max-storage")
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
            crate::test_textures::finish_frame(&ctx, &mut frame);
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

/// Rail geometry, input and painting. Both skins retain their own presentation.
pub(super) mod rail {
    use super::super::*;

    /// Reference CSS strokes in Steam Settings, not a change to app zoom.
    /// The same-device R8 ratio is consistent between the 430 / 456 rail and
    /// 449x72 / 475x76 standard selectors. Body glyphs and platform actions
    /// keep their own scale and input paths.
    pub(in crate::bigpicture::settings) fn steam_settings_reference_scale(scale: f32) -> f32 {
        primitives::sanitize_scale(scale) * 1.06
    }

    #[derive(Clone, Copy)]
    pub(in crate::bigpicture::settings) struct SteamSettingsLayout {
        pub(in crate::bigpicture::settings) rail: Rect,
        pub(in crate::bigpicture::settings) pane: Rect,
        pub(in crate::bigpicture::settings) list: Rect,
        pub(in crate::bigpicture::settings) content_x: f32,
        pub(in crate::bigpicture::settings) content_w: f32,
        pub(in crate::bigpicture::settings) header_top: f32,
        pub(in crate::bigpicture::settings) rows_top: f32,
        pub(in crate::bigpicture::settings) rail_scale: f32,
        calibrated_rail: bool,
    }

    impl SteamSettingsLayout {
        pub(in crate::bigpicture::settings) fn rail_row_height(self, ppp: f32) -> f32 {
            if self.calibrated_rail {
                steam_theme_nav::fit_launcher_rail_row_height(
                    self.list.height(), self.rail_scale, ppp, steam_skin_settings::MIN_TOUCH_TARGET_PX,
                )
            } else {
                steam_skin_settings::scaled_rail_row_height(self.rail_scale)
            }
        }
    }

    #[cfg(test)]
    pub(in crate::bigpicture::settings) fn steam_settings_layout(view: Rect, scale: f32) -> SteamSettingsLayout {
        settings_layout(view, scale, None)
    }

    fn settings_layout(view: Rect, scale: f32, launcher_rail_scale: Option<f32>) -> SteamSettingsLayout {
        let s = primitives::sanitize_scale(scale);
        let rail_scale = launcher_rail_scale.unwrap_or_else(|| steam_settings_reference_scale(s));
        let (rail, pane) = crate::bigpicture::steam_ui::settings_paint::columns(
            view, steam_rail_width(view.width(), rail_scale),
        );
        // Official o-76 / o-78: the first category starts below the global
        // chrome, with no duplicated title row inside the rail.
        let list = rail;
        let gutter = (view.width() * if view.width() / s >= 1500.0 { 0.04 } else { 0.028 })
            .min(pane.width() * 0.15).max(0.0);
        // First card is about 3px too far down on the R8 1080p capture.
        let header_top = view.top() + 22.0 * s;
        SteamSettingsLayout {
            rail,
            pane,
            list,
            content_x: pane.left() + gutter,
            content_w: (pane.width() - 2.0 * gutter).max(0.0).min(steam_skin_settings::MAX_CONTENT_WIDTH * s),
            header_top,
            rows_top: header_top + 46.0 * s,
            rail_scale,
            calibrated_rail: launcher_rail_scale.is_some(),
        }
    }

    /// The launcher reference leaves a small additional inset inside the legacy
    /// chrome bounds. Reserve it in the rail only: right cards are already aligned.
    pub(in crate::bigpicture::settings) fn steam_settings_paint_layout(
        view: Rect, scale: f32, launcher: bool, launcher_rail_scale: Option<f32>,
    ) -> SteamSettingsLayout {
        let mut layout = settings_layout(view, scale, launcher_rail_scale);
        if launcher && layout.list.is_positive() {
            let s = launcher_rail_scale.map_or_else(
                || primitives::sanitize_scale(scale),
                |rail| rail / steam_settings_reference_scale(1.0),
            );
            let cap = layout.list.height() * 0.12;
            let top = (2.5 * s).min(cap);
            let bottom = (2.8 * s).min(cap);
            layout.list = Rect::from_min_max(
                layout.list.min + vec2(0.0, top), layout.list.max - vec2(0.0, bottom),
            );
        }
        layout
    }

    pub(in crate::bigpicture::settings) fn steam_settings_heading_geometry(layout: SteamSettingsLayout, scale: f32, launcher: bool) -> (Rect, f32) {
        let s = primitives::sanitize_scale(scale);
        // In the R11 paired captures, heading ink is 7–9% narrower than
        // the Steam reference. Keep the existing font family and column clip.
        let rise = if launcher { 0.55 * s } else { 0.0 };
        let ink_scale = if launcher { primitives::sanitize_scale(1.08 * s) } else { s };
        let rect = Rect::from_min_size(
            pos2(layout.content_x, layout.header_top - rise), vec2(layout.content_w, 38.0 * s),
        );
        (rect, ink_scale)
    }

    pub(in crate::bigpicture::settings) fn paint_steam_settings_columns(p: &egui::Painter, layout: SteamSettingsLayout) {
        crate::bigpicture::steam_ui::settings_paint::paint_settings_body_columns(p, layout.rail, layout.pane);
    }

    pub(in crate::bigpicture::settings) fn paint_unavailable_settings_category(
        p: &egui::Painter, rect: Rect, title: &str, s: f32, viewport_w: f32,
    ) {
        if !rect.is_positive() || !rect.intersects(p.clip_rect()) {
            return;
        }
        let (_, x, _) = steam_skin_settings::rail_label_metrics(rect, viewport_w, s, false);
        let width = (rect.right() - x - 12.0 * s).max(1.0);
        paint::line(
            p, pos2(x, rect.center().y - 7.0 * s), Align2::LEFT_CENTER,
            title,
            w::font_medium(16.0 * s), steam_skin_settings::COLOR_TEXT_SECONDARY, width,
        );
        paint::line(
            p, pos2(x, rect.center().y + 11.0 * s), Align2::LEFT_CENTER,
            t!("Not available in Aurora"),
            w::font(11.0 * s), steam_skin_settings::COLOR_TEXT_SECONDARY, width,
        );
    }

    /// D-pad focus can already point at the *next* category before the body
    /// changes. In a submenu or the right pane the current category, not the
    /// child row, is still the left rail's scroll anchor. Only a rail gesture
    /// suspends it; ordinary navigation in the right pane must not undo that.
    fn rail_follow_intent(
        focus: &crate::bigpicture::focus::Focus, selected: usize, count: usize,
        launcher: bool, wheel: f32,
    ) -> (Option<usize>, bool, bool) {
        let opening = focus.current.is_none();
        let focused = (0..count).find(|&i| focus.current == Some(nav_id(i)));
        let section = focused.or_else(|| (opening || launcher).then_some(selected));
        let rail_input = !launcher || focused.is_some();
        let manual = !opening && (wheel != 0.0 || (rail_input && focus.by_pointer));
        let navigating = opening || (rail_input && (focus.last_dir.is_some()
            || (launcher && focus.moved && !focus.by_pointer)));
        (section, manual, navigating)
    }

    /// Use the actual painted aperture, not the nominal pane hidden by its
    /// parent. Keep the usual bottom breathing room only if a whole row fits.
    fn launcher_rail_view(clip: Rect, row_height: f32, scale: f32) -> (f32, f32) {
        let height = clip.height();
        let reserve = (8.0 * scale).min((height - row_height).max(0.0));
        (clip.top(), height - reserve)
    }

    /// Reserve the next actionable category and a little context below it,
    /// using the real laid-out slots (including intervening group gaps).
    /// A compact aperture must still prioritize the current complete row.
    fn launcher_rail_context_end(
        slots: &[steam_theme_nav::RailSlot], selected: usize, view: f32, margin: f32,
    ) -> f32 {
        let current = slots[selected];
        let end = current.top + current.height;
        let Some(next) = slots[selected + 1..].iter().find(|slot| slot.entry.section().is_some()) else {
            return end;
        };
        let next_end = next.top + next.height;
        let room_below = view - 2.0 * margin - (next_end - current.top);
        if room_below.is_finite() && room_below >= 0.0 {
            // The reference also gives a glimpse of what follows. Cap that
            // lookahead by the actual aperture, not a fixed device pixel offset.
            next_end + room_below.min(next.height * 0.25)
        } else {
            end
        }
    }

    /// A cut-off neighbor is paint only for the pointer. The real row rect
    /// is still passed to Focus::item for D-pad travel and subsequent reveal.
    fn launcher_hit_clip(row: Rect, clip: Rect) -> Rect {
        if row.is_positive() && clip.is_positive() && clip.contains_rect(row) {
            clip
        } else {
            Rect::NOTHING
        }
    }

    /// Only the static Settings categories already admitted by
    /// `BigPicture::public_reader_scope` may expose their fixed localized
    /// enum title on the left rail. Unadmitted pages, placeholders and
    /// arbitrary strings never enter the reader arbiter.
    fn reader_public_rail_label(
        section: usize,
        category: steam_skin_settings::SteamSettingsCategory,
        lang: i18n::Lang,
    ) -> Option<&'static str> {
        match (section, category) {
            (DISPLAY, steam_skin_settings::SteamSettingsCategory::Display)
            | (ACCESSIBILITY, steam_skin_settings::SteamSettingsCategory::Accessibility)
            | (NOTIFICATIONS, steam_skin_settings::SteamSettingsCategory::Notifications) => {
                Some(category.title(lang))
            }
            _ => None,
        }
    }

    fn rail_reader_host_allowed(
        bp: &BigPicture,
        ctx: &egui::Context,
        demo: bool,
        exiting: bool,
        overlay_visible: bool,
    ) -> bool {
        ctx.viewport_id() == egui::ViewportId::ROOT
            && bp.active
            && !bp.in_game()
            && !demo
            && !exiting
            && !overlay_visible
            && listed_dropdown_root(bp)
            && !bp.is_lock_screen_active()
            && !bp.launch_modal_owns_input()
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            && !settings_dropdown_open(bp)
            && !settings_dropdown_closed_this_frame(bp, ctx)
    }

    #[allow(clippy::too_many_arguments)]
    fn offer_public_rail_reader_label(
        bp: &BigPicture,
        nav_child: &Ui,
        painter_clip: Rect,
        id: Id,
        section: usize,
        category: steam_skin_settings::SteamSettingsCategory,
        lang: i18n::Lang,
        rect: Rect,
        hit_clip: Rect,
        focused: bool,
        selected: bool,
        host_allowed: bool,
    ) {
        if !host_allowed || !focused || !selected || !nav_child.is_enabled() || !nav_child.is_visible() {
            return;
        }
        let ctx = nav_child.ctx();
        if ctx.viewport_id() != egui::ViewportId::ROOT {
            return;
        }
        let finite = rect.is_positive()
            && rect.min.x.is_finite() && rect.min.y.is_finite()
            && rect.max.x.is_finite() && rect.max.y.is_finite();
        let visible = rect.intersect(hit_clip).intersect(nav_child.clip_rect());
        if !finite || visible != rect || !painter_clip.contains_rect(rect)
            || bp.focus.reader_visible_focus(ctx) != Some(id)
        {
            return;
        }
        if let Some(label) = reader_public_rail_label(section, category, lang) {
            crate::bigpicture::focus::offer_reader_label(ctx, id, true, label);
        }
    }


    #[cfg(test)]
    mod launcher_fit_tests {
        use super::*;
        use crate::bigpicture::focus::{Focus, Scroller};

        #[test]
        fn w52_settings_rail_fit_uses_the_focused_destination_or_current_body_category() {
            let mut focus = Focus::default();
            let count = STORE_SETTINGS + 1;
            let intent = |f: &Focus, wheel| rail_follow_intent(f, KEYBOARD, count, true, wheel);
            assert_eq!(intent(&focus, 0.0), (Some(KEYBOARD), false, true)); // cold deep link
            focus.current = Some(nav_id(APPEARANCE));
            focus.last_dir = Some(Dir::Down);
            assert_eq!(intent(&focus, 0.0), (Some(APPEARANCE), false, true));

            // Enter the Keyboard body/submenu. A right-pane hover neither
            // removes the left anchor nor counts as a wheel gesture there.
            focus.current = Some(Id::new("synthetic-keyboard-body"));
            focus.by_pointer = true;
            assert_eq!(intent(&focus, 0.0), (Some(KEYBOARD), false, false));
            assert_eq!(rail_follow_intent(&focus, KEYBOARD, count, false, 0.0).0, None);
            let row = Some((nav_id(KEYBOARD), 600.0, 680.0));
            let mut paused = None;
            for (wheel, reveal) in [(0.0, true), (21.0, false), (0.0, false)] {
                let (_, manual, navigating) = intent(&focus, wheel);
                assert_eq!(follow_row(&mut paused, row, manual, navigating).is_some(), reveal);
            }
            // Back returns to the actual rail even if a wheel has residual motion.
            focus.last_dir = None;
            focus.redirect_direction(nav_id(KEYBOARD));
            let (_, manual, navigating) = intent(&focus, 2.0);
            assert_eq!(follow_row(&mut paused, row, manual, navigating), Some((600.0, 680.0)));
        }

        #[test]
        fn w52_settings_rail_fit_reveals_whole_first_last_and_middle_at_actual_scale() {
            let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
            for (user, css) in [(1.0, Some(1.42)), (1.0, None), (1.15, None), (1.25, None), (1.5, None)] {
                let layout = steam_settings_paint_layout(view, 1.38 * user, true, css);
                let h = layout.rail_row_height(1.0);
                let (slots, extent) = steam_theme_nav::layout_launcher_rail_rows(
                    steam_theme_nav::launcher_rail_entries(), h, layout.rail_scale);
                // Parent clipping and a compact window with room for exactly
                // one row: scroll range and input use that same painted box.
                let full = layout.list;
                for clip in [full, full.shrink2(vec2(0.0, 19.0)),
                    Rect::from_min_size(full.min, vec2(full.width(), h + 1.0))] {
                    let (origin, visible) = launcher_rail_view(clip, h, layout.rail_scale);
                    let mut sc = Scroller::default();
                    for section in [SYSTEM, KEYBOARD, APPEARANCE, SECURITY, STORE_SETTINGS, SYSTEM] {
                        let slot = slots.iter().find(|r| r.entry.section() == Some(section)).unwrap();
                        sc.reveal(slot.top, slot.top + slot.height, visible, 16.0 * user);
                        sc.clamp(extent + 40.0 * user, visible);
                        let r = crate::bigpicture::steam_ui::settings_paint::rail_row(
                            layout.rail, origin + (slot.top - sc.target), h);
                        assert!(clip.expand(0.001).contains_rect(r), "section={section} user={user}");
                    }
                }
            }
        }


        #[test]
        fn w53_settings_rail_reveal_keeps_next_live_row_outside_footer() {
            let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1022.0));
            for (user, css, ppp) in [(1.0, Some(1.42), 1.0), (1.15, None, 1.42),
                (1.25, None, 1.0), (1.5, None, 1.5)] {
                let s = 1.38 * user;
                let layout = steam_settings_paint_layout(view, s, true, css);
                let h = layout.rail_row_height(ppp);
                let (slots, extent) = steam_theme_nav::layout_launcher_rail_rows(
                    steam_theme_nav::launcher_rail_entries().map(|e| gap1a::reference_slot(e, true)),
                    h, layout.rail_scale);
                let sections = [OVERLAY, GAME_RECORDING, #[cfg(target_os = "linux")] COMPATIBILITY];
                let margin = 16.0 * s;
                for section in sections {
                    let index = slots.iter().position(|slot| slot.entry.section() == Some(section)).unwrap();
                    let current = slots[index];
                    let next = slots[index + 1..].iter().find(|slot| slot.entry.section().is_some()).unwrap();
                    let clip = layout.list.shrink2(vec2(0.0, 6.0 * s)); // a real parent clip, above footer
                    let (origin, visible) = launcher_rail_view(clip, h, layout.rail_scale);
                    let end = launcher_rail_context_end(&slots, index, visible, margin);
                    assert!(end >= next.top + next.height);
                    let mut sc = Scroller::default();
                    sc.reveal(current.top, end, visible, margin);
                    sc.clamp(extent + 40.0 * s, visible);
                    for slot in [current, *next] {
                        let rect = crate::bigpicture::steam_ui::settings_paint::rail_row(
                            layout.rail, origin + slot.top - sc.target, slot.height);
                        assert!(clip.expand(0.001).contains_rect(rect), "section={section} user={user}");
                        assert!(launcher_hit_clip(rect, clip).is_positive());
                    }
                    // An aperture only big enough for the focus target must
                    // not trade away that row to make a neighbor look visible.
                    let thin = Rect::from_min_size(clip.min, vec2(clip.width(), h + 1.0));
                    let (top, visible) = launcher_rail_view(thin, h, layout.rail_scale);
                    let end = launcher_rail_context_end(&slots, index, visible, margin);
                    assert_eq!(end, current.top + current.height);
                    sc.reveal(current.top, end, visible, margin);
                    sc.clamp(extent + 40.0 * s, visible);
                    let rect = crate::bigpicture::steam_ui::settings_paint::rail_row(
                        layout.rail, top + current.top - sc.target, h);
                    assert!(thin.expand(0.001).contains_rect(rect));
                }
                let last = slots.iter().rposition(|slot| slot.entry.section().is_some()).unwrap();
                assert_eq!(launcher_rail_context_end(&slots, last, layout.list.height(), margin),
                    slots[last].top + slots[last].height);
            }
        }

        #[test]
        fn w52_settings_rail_fit_localized_category_text_stays_inside_the_real_row() {
            use i18n::Lang;
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
            let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
            for (user, css) in [(1.0, Some(1.42)), (1.0, None), (1.25, None), (1.5, None)] {
                let layout = steam_settings_paint_layout(view, 1.38 * user, true, css);
                let row = crate::bigpicture::steam_ui::settings_paint::rail_row(
                    layout.rail, layout.list.top(), layout.rail_row_height(1.0));
                for (section, lang) in [(APPEARANCE, Lang::French), (APPEARANCE, Lang::Spanish),
                    (KEYBOARD, Lang::Russian), (SECURITY, Lang::Russian)] {
                    let category = section_to_steam_category(section);
                    let title = category.title(lang);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        steam_skin_settings::paint_settings_rail_row_with_reference(
                            &ui.painter().with_clip_rect(layout.list), row, category, lang,
                            steam_skin_settings::SettingsRailRowState {
                                selected: true, focused: true, launcher_reference_icons: true,
                            }, layout.rail_scale, screen.width(), css.is_some());
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.job.text == title && !t.galley.elided
                        && row.expand(0.51).contains_rect(t.visual_bounding_rect()))), "{lang:?} {title} {user}");
                    assert!(launcher_hit_clip(row, layout.list).contains_rect(row));
                }
            }
        }

        #[test]
        fn w52_settings_rail_fit_clipped_neighbor_has_no_pointer_but_remains_a_dpad_target() {
            use crate::bigpicture::focus::reader as focus_reader;
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let keyboard = nav_id(KEYBOARD);
            let neighbor = nav_id(APPEARANCE);
            focus.current = Some(keyboard);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 220.0));
            let clip = Rect::from_min_max(pos2(8.0, 20.0), pos2(280.0, 135.0));
            let first = Rect::from_min_size(clip.min, vec2(clip.width(), 80.0));
            let partial = first.translate(vec2(0.0, 80.0));
            let at = pos2(90.0, 123.0); // inside the visible fragment, not a full row
            let mut frame = |events, dir, visible: Rect| {
                let mut result = (false, false, false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.begin(ui, dir, false);
                    focus.item(ui, keyboard, first, launcher_hit_clip(first, visible), Place::Bar);
                    let hit = focus.item(ui, neighbor, partial, launcher_hit_clip(partial, visible), Place::Bar);
                    result = (hit.focused, hit.activated, hit.response.is_some());
                    focus.end(&[keyboard], keyboard);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                result
            };
            let button = |pressed| egui::Event::PointerButton {
                pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            assert_eq!(frame(vec![], None, clip), (false, false, false));
            assert_eq!(frame(vec![egui::Event::PointerMoved(at), button(true)], None, clip), (false, false, false));
            assert_eq!(frame(vec![button(false)], None, clip), (false, false, false));
            assert_eq!(frame(vec![], Some(Dir::Down), clip), (true, false, false));
            // Same ID after reveal: a new tap on the *whole* row works.
            let all = Rect::from_min_max(clip.min, partial.max);
            assert_eq!(frame(vec![], None, all), (true, false, true));
            frame(vec![button(true)], None, all);
            assert_eq!(frame(vec![button(false)], None, all), (true, true, true));

            // Clipped neighbor focus also stays silent for the Reader until the
            // full row fits; unadmitted categories never speak even when revealed.
            let scope = focus_reader::Scope {
                owner: 7, login: 1, visit: 2, layer: focus_reader::Layer::Page,
            };
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.stack = vec![Page::Settings];
            for (section, expected_after_reveal) in [
                (ACCESSIBILITY, Some(section_to_steam_category(ACCESSIBILITY).title(i18n::Lang::English))),
                (APPEARANCE, None),
            ] {
                let reader_ctx = egui::Context::default();
                let first_id = nav_id(KEYBOARD);
                let target_id = nav_id(section);
                bp.settings.section = section;
                bp.focus = Focus::default();
                bp.focus.current = Some(first_id);
                let mut run_pass = |dir: Option<Dir>, visible_clip: Rect| {
                    let mut effect = focus_reader::Effect::None;
                    let mut current_focus = None;
                    let mut visible_focus = None;
                    let mut out = reader_ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                        |ui| {
                            focus_reader::begin(ui.ctx(), true);
                            focus_reader::begin_layer(ui.ctx(), Some(scope));
                            bp.focus.begin(ui, dir, false);
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(visible_clip));
                            child.set_clip_rect(visible_clip);
                            let clip_first = launcher_hit_clip(first, visible_clip);
                            bp.focus.item(&child, first_id, first, clip_first, Place::Bar);
                            let clip_partial = launcher_hit_clip(partial, visible_clip);
                            let hit = bp.focus.item(&child, target_id, partial, clip_partial, Place::Bar);
                            let allowed = rail_reader_host_allowed(&bp, child.ctx(), false, false, false);
                            offer_public_rail_reader_label(
                                &bp, &child, child.painter().clip_rect(), target_id, section,
                                section_to_steam_category(section), i18n::Lang::English,
                                partial, clip_partial, hit.focused, true, allowed,
                            );
                            bp.focus.end(&[first_id], first_id);
                            current_focus = bp.focus.current;
                            visible_focus = bp.focus.reader_visible_focus(ui.ctx());
                            let _ = focus_reader::select_public(
                                ui.ctx(), Some(scope), current_focus, visible_focus,
                            );
                            effect = focus_reader::end(ui.ctx(), true);
                        },
                    );
                    crate::test_textures::finish_frame(&reader_ctx, &mut out);
                    (effect, current_focus, visible_focus)
                };
                assert_eq!(run_pass(None, clip), (focus_reader::Effect::None, Some(first_id), Some(first_id)));
                // D-pad lands on clipped neighbor: logical focus moves, no speech.
                let (clipped_effect, clipped_focus, clipped_visible) = run_pass(Some(Dir::Down), clip);
                assert_eq!(clipped_effect, focus_reader::Effect::None);
                assert_eq!(clipped_focus, Some(target_id));
                assert!(clipped_visible.is_none());
                // After full reveal, only admitted categories announce.
                let (revealed, revealed_focus, revealed_visible) = run_pass(None, all);
                assert_eq!(revealed_focus, Some(target_id));
                assert_eq!(revealed_visible, Some(target_id));
                match expected_after_reveal {
                    Some(label) => assert_eq!(revealed, focus_reader::Effect::Speak(label.to_owned())),
                    None => assert_eq!(revealed, focus_reader::Effect::None),
                }
            }
        }

        #[test]
        fn m29v_reader_announces_live_settings_rail_without_body_fallback() {
            use crate::bigpicture::focus::reader as focus_reader;
            use crate::bigpicture::quick_access::{QuickAccess, Section as QamSection};
            use i18n::Lang;

            let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));

            for lang in [Lang::English, Lang::SimplifiedChinese, Lang::French] {
                for manual_scale in [0.85_f32, 1.25_f32] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|opts| opts.max_passes = 2.try_into().unwrap());
                    ui::install_fonts(&ctx);
                    let s = 1.38 * manual_scale;
                    let layout = steam_settings_paint_layout(view, s, true, None);
                    let nav_h = layout.rail_row_height(1.0);
                    let (slots, extent) = steam_theme_nav::layout_launcher_rail_rows(
                        steam_theme_nav::launcher_rail_entries(), nav_h, layout.rail_scale,
                    );
                    let mut bp = BigPicture { active: true, ..Default::default() };
                    bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                    bp.stack = vec![Page::Settings];
                    bp.settings.section = ACCESSIBILITY;
                    let mut prefs = bp.settings.accessibility_cfg.reader_settings();
                    prefs.enabled = true;
                    bp.settings.accessibility_cfg.set_reader_settings(prefs);
                    bp.settings.accessibility_cfg.ui_text_scale_pct = 150;
                    let initial_cfg = bp.settings.accessibility_cfg.clone();

                    let scope = focus_reader::Scope {
                        owner: 42, login: 3, visit: 1, layer: focus_reader::Layer::Page,
                    };
                    let acc_body_id = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-volume"));
                    let acc_body_label = "Reader Volume 80%";
                    let disp_body_id = Id::unique(("bp-set-row", DISPLAY, "gen-scale"));
                    let disp_body_label = "Interface size 125%";
                    let body_rect = Rect::from_min_size(
                        pos2(layout.content_x, layout.rows_top),
                        vec2(layout.content_w.min(600.0), 64.0 * s),
                    );

                    // Helper running one retained pass with both real rail slot registration
                    // and real body accessibility label map (proving no body fallback on rail).
                    // Returns (final_effect, discarded_pass0_effect).
                    let run_frame = |bp: &mut BigPicture,
                                     nav_clip: Rect,
                                     body_target: (Id, &str),
                                     discard_first_pass: bool,
                                     fake_pause: bool,
                                     override_scope: Option<focus_reader::Scope>,
                                     qam_cover: bool|
                     -> (focus_reader::Effect, Option<focus_reader::Effect>) {
                        let mut pass_effects = Vec::new();
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                            |ui| {
                                let pass_idx = ui.ctx().current_pass_index();
                                if discard_first_pass && pass_idx == 0 {
                                    ui.ctx().request_discard("synthetic provisional settings pass");
                                }
                                let frame_nr = ui.ctx().cumulative_frame_nr();
                                let pass_nr = ui.ctx().cumulative_pass_nr();
                                let map_key = Id::new(("w50-reader-accessibility-labels", ui.ctx().viewport_id()));
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(
                                        map_key,
                                        (frame_nr, pass_nr, vec![(body_target.0, body_target.1.to_owned())]),
                                    );
                                });
                                focus_reader::begin(ui.ctx(), true);
                                focus_reader::begin_layer(ui.ctx(), Some(scope));

                                if fake_pause {
                                    bp.focus.pause_frame();
                                } else {
                                    bp.focus.begin(ui, None, false);
                                }

                                let (nav_top, nav_view) = launcher_rail_view(nav_clip, nav_h, layout.rail_scale);
                                let active_section = bp.settings.section;
                                let sc = bp.scroller("nav");
                                if let Some(slot) = slots.iter().find(|slot| slot.entry.section() == Some(active_section)) {
                                    sc.reveal(slot.top, slot.top + slot.height, nav_view, 16.0 * s);
                                    sc.clamp(extent + 40.0 * s, nav_view);
                                    sc.pos = sc.target;
                                }
                                let nav_pos = sc.pos;

                                let mut nav_child = ui.new_child(egui::UiBuilder::new().max_rect(layout.list));
                                nav_child.set_clip_rect(nav_clip);
                                let np = nav_child.painter().clone();
                                let host_allowed = nav_clip.is_positive()
                                    && rail_reader_host_allowed(bp, nav_child.ctx(), false, false, false);
                                for slot in &slots {
                                    let r = crate::bigpicture::steam_ui::settings_paint::rail_row(
                                        layout.rail, nav_top + (slot.top - nav_pos), slot.height,
                                    );
                                    let Some(i) = slot.entry.section() else {
                                        continue; // Divider / Unavailable placeholders never register
                                    };
                                    let id = nav_id(i);
                                    let hit_clip = launcher_hit_clip(r, nav_clip);
                                    let hit = bp.focus.item(&nav_child, id, r, hit_clip, Place::Bar);
                                    let cat = section_to_steam_category(i);
                                    steam_skin_settings::paint_settings_rail_row_with_reference(
                                        &np, r, cat, lang,
                                        steam_skin_settings::SettingsRailRowState {
                                            selected: bp.settings.section == i,
                                            focused: hit.focused,
                                            launcher_reference_icons: true,
                                        },
                                        layout.rail_scale, screen.width(), layout.calibrated_rail,
                                    );
                                    offer_public_rail_reader_label(
                                        bp, &nav_child, np.clip_rect(), id, i, cat, lang,
                                        r, hit_clip, hit.focused, bp.settings.section == i, host_allowed,
                                    );
                                }
                                // Register body control via standard Focus::item -> offer_accessibility bridge.
                                bp.focus.item(ui, body_target.0, body_rect, view, Place::Page);
                                bp.focus.end(&[nav_id(bp.settings.section)], nav_id(bp.settings.section));

                                let visible = bp.focus.reader_visible_focus(ui.ctx());
                                let selected = if qam_cover {
                                    let qam_scope = focus_reader::Scope {
                                        layer: focus_reader::Layer::Qam, ..scope
                                    };
                                    focus_reader::begin_layer(ui.ctx(), Some(qam_scope));
                                    focus_reader::select_public(ui.ctx(), Some(qam_scope), None, None)
                                } else {
                                    let final_scope = override_scope.or(Some(scope));
                                    focus_reader::select_public(ui.ctx(), final_scope, bp.focus.current, visible)
                                };
                                let ended = focus_reader::end(ui.ctx(), true);
                                pass_effects.push((pass_idx, ui.ctx().will_discard(), visible, selected, ended));
                            },
                        );
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        // Model the actual dispatch ordering: select_public
                        // can immediately Cancel, and then end coalesces it.
                        // Neither effect may be dropped or sent twice.
                        assert_eq!(pass_effects.len(), if discard_first_pass { 2 } else { 1 });
                        let mut discarded = None;
                        let mut effect = focus_reader::Effect::None;
                        for (pass_idx, provisional, visible, selected, ended) in pass_effects {
                            assert_eq!(provisional, discard_first_pass && pass_idx == 0);
                            assert!(matches!(&selected, focus_reader::Effect::None | focus_reader::Effect::Cancel));
                            let accepted = if selected != focus_reader::Effect::None {
                                assert_eq!(ended, focus_reader::Effect::None);
                                selected
                            } else {
                                ended
                            };
                            if provisional {
                                // The actual egui discarded paint contributes
                                // no visible focus, and cannot Speak/Recover.
                                assert!(visible.is_none());
                                assert!(matches!(&accepted, focus_reader::Effect::None | focus_reader::Effect::Cancel));
                                discarded = Some(accepted);
                            } else {
                                effect = accepted;
                            }
                        }
                        (effect, discarded)
                    };

                    // 1. Body value speaks first (Accessibility slider).
                    bp.focus.current = Some(acc_body_id);
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(acc_body_label.to_owned()),
                        "lang={lang:?} scale={manual_scale}"
                    );

                    // 2. Left to Accessibility rail -> speaks fixed localized category name, not body label.
                    bp.focus.current = Some(nav_id(ACCESSIBILITY));
                    let acc_title = section_to_steam_category(ACCESSIBILITY).title(lang).to_owned();
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(acc_title.clone()),
                        "lang={lang:?} scale={manual_scale}"
                    );

                    // 3. Admitted rail rows Display & Notifications announce their localized enum titles.
                    bp.settings.section = DISPLAY;
                    bp.focus.current = Some(nav_id(DISPLAY));
                    let disp_title = section_to_steam_category(DISPLAY).title(lang).to_owned();
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(disp_title.clone()),
                        "lang={lang:?} scale={manual_scale}"
                    );

                    bp.settings.section = NOTIFICATIONS;
                    bp.focus.current = Some(nav_id(NOTIFICATIONS));
                    let notif_title = section_to_steam_category(NOTIFICATIONS).title(lang).to_owned();
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(notif_title),
                        "lang={lang:?} scale={manual_scale}"
                    );

                    // 4. Right into Display body value -> speaks right-side value again.
                    bp.settings.section = DISPLAY;
                    bp.focus.current = Some(disp_body_id);
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(disp_body_label.to_owned()),
                        "lang={lang:?} scale={manual_scale}"
                    );

                    // 5. Return to Display rail, then verify container clipping cancels speech.
                    bp.focus.current = Some(nav_id(DISPLAY));
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(disp_title.clone()),
                    );
                    let clipped_rail = Rect::from_min_size(layout.list.min, vec2(layout.list.width(), (nav_h * 0.5).max(1.0)));
                    assert_eq!(
                        run_frame(&mut bp, clipped_rail, (disp_body_id, disp_body_label), false, false, None, false).0,
                        focus_reader::Effect::CancelClipped
                    );

                    // 6. The exact clipped pickup survives only the provisional pass;
                    // the fully visible retained paint must recover it once.
                    let (retained_after_discard, pass0_discarded) =
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), true, false, None, false);
                    assert_eq!(pass0_discarded, Some(focus_reader::Effect::None));
                    assert_eq!(
                        retained_after_discard,
                        focus_reader::Effect::RecoverClipped(disp_title.clone())
                    );

                    // 7. QAM cover revokes live Display rail speech.
                    bp.quick_access = Some(QuickAccess::new(1.0, QamSection::System));
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (disp_body_id, disp_body_label), false, false, None, true).0,
                        focus_reader::Effect::Cancel,
                    );
                    bp.quick_access = None;

                    // 8. Re-establish Accessibility rail, then verify PIN restriction revokes speech.
                    bp.settings.section = ACCESSIBILITY;
                    bp.focus.current = Some(nav_id(ACCESSIBILITY));
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(acc_title.clone()),
                    );
                    let pin = family_pin::PinCode::from_digits("1234").expect("valid pin");
                    bp.pin_controller_mut().set_pin(&pin);
                    bp.pin_controller_mut().lock();
                    assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings));
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Cancel,
                    );
                    bp.pin_controller = None;

                    // 9. Paused / fake in-page focus never speaks and revokes prior speech.
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(acc_title.clone()),
                    );
                    assert!(matches!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, true, None, false).0,
                        focus_reader::Effect::Cancel | focus_reader::Effect::CancelClipped
                    ));

                    // 10. Account / login generation change revokes speech.
                    assert!(matches!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, None, false).0,
                        focus_reader::Effect::Speak(ref spoken)
                            | focus_reader::Effect::RecoverClipped(ref spoken)
                            if spoken == &acc_title
                    ));
                    let rotated_account = focus_reader::Scope { owner: 99, login: 4, ..scope };
                    assert_eq!(
                        run_frame(&mut bp, layout.list, (acc_body_id, acc_body_label), false, false, Some(rotated_account), false).0,
                        focus_reader::Effect::Cancel,
                    );

                    // 11. Unadmitted categories never produce a rail label.
                    for unadmitted in [SYSTEM, INTERNET, STORAGE, BLUETOOTH, POWER, AUDIO, CONTROLLER, KEYBOARD, APPEARANCE, SECURITY, FRIENDS_CHAT, DOWNLOADS] {
                        assert!(reader_public_rail_label(unadmitted, section_to_steam_category(unadmitted), lang).is_none());
                    }

                    // 12. Pure rail navigation never mutates accessibility configuration.
                    assert_eq!(bp.settings.accessibility_cfg, initial_cfg);
                }
            }
        }
    }

    // Egui resolves a primary down against the previous paint. Keep only
    // actually whole live rows; a recycled ID alone cannot authorize an up.
    #[derive(Clone, Default)]
    struct AutoRailContact {
        frame: Option<u64>,
        visit: Option<u64>,
        clip: Option<Rect>,
        whole: Vec<(Id, Rect)>,
        armed: Option<(Id, Rect)>,
        retired: bool,
        blocked_frame: Option<u64>,
    }

    impl AutoRailContact {
        fn update(&mut self, frame: u64, visit: Option<u64>, clip: Rect,
            down: Option<egui::Pos2>, up: Option<egui::Pos2>, held: bool, released_id: Option<Id>,
            rows: impl Iterator<Item = (Id, Rect)>,
        ) -> bool {
            let fresh = self.frame != Some(frame);
            let adjacent = self.frame.is_some_and(|last| last == frame || last.checked_add(1) == Some(frame));
            if fresh && adjacent && !self.retired && self.armed.is_none()
                && let Some(point) = down
            {
                let mut hits = self.whole.iter().copied().filter(|(_, r)| r.contains(point));
                self.armed = hits.next();
                self.retired = hits.next().is_some(); // a shared edge has no unique owner
            }
            self.whole.clear();
            if visit.is_some() { self.whole.extend(rows); }
            if let Some((id, row)) = self.armed {
                self.retired |= !adjacent || self.visit != visit || self.clip != Some(clip)
                    || !self.whole.contains(&(id, row)) || up.is_some_and(|p| !row.contains(p));
            }
            // If egui still credits a current rail ID, require its actual
            // matching down witness. An up inherited from a covered/foreign
            // surface must not gain authority just by landing on a whole row.
            if let Some(id) = released_id && self.whole.iter().any(|&(row, _)| row == id) {
                self.retired |= self.armed.is_none_or(|(owner, _)| owner != id);
            }
            if self.retired && (held || down.is_some() || up.is_some()) { self.blocked_frame = Some(frame); }
            if !held {
                self.armed = None;
                self.retired = false;
            }
            self.frame = Some(frame);
            self.visit = visit;
            self.clip = Some(clip);
            self.blocked_frame == Some(frame)
        }
    }

    fn auto_rail_contact_blocked(ui: &Ui, visit: Option<u64>, clip: Rect,
        whole_rows: impl Iterator<Item = (Id, Rect)>,
    ) -> bool {
        // Read all Context/input state before borrowing the Context data map.
        let ctx = ui.ctx();
        let key = Id::unique(("ordinary-settings-auto-rail-contact", ctx.viewport_id()));
        let frame = ctx.cumulative_frame_nr();
        let (down, up, held) = ui.input(|input| {
            let (mut down, mut up) = (None, None);
            for event in &input.raw.events {
                if let egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } = event {
                    if *pressed { down = Some(*pos); } else { up = Some(*pos); }
                }
            }
            (down, up, input.pointer.primary_down())
        });
        let released_id = up.and_then(|_| ctx.interaction_snapshot(|s| s.clicked));
        ctx.data_mut(|d| d.get_temp_mut_or_default::<AutoRailContact>(key)
            .update(frame, visit, clip, down, up, held, released_id, whole_rows))
    }

    /// Return the detail column and whether the selected rail row requested entry.
    pub(in crate::bigpicture::settings) fn draw(
        bp: &mut BigPicture, ui: &mut Ui, f: &Frame, steam_layout: Option<SteamSettingsLayout>,
        body_top: f32, list: &[(&str, &str)], semantic_rows: bool, skin_overlay: bool,
        require_whole_entry: bool, ordinary_auto_rail: bool, right_source: Option<Id>,
    ) -> (f32, f32, bool, bool) {
        let s = f.s;
        let steam_skin = steam_layout.is_some();
        let reduced_motion = f.app.prefs.bigpicture_instant_menus;
        // A single rail rect owns Steam paint, row hits and the split with the right pane.
        let (rail, x, width) = match steam_layout {
            Some(layout) => (layout.rail, layout.content_x, layout.content_w),
            None => {
                let (rail, content) = default_settings_columns(f.view, f.pad, s);
                (rail, content.left(), content.width())
            }
        };
        let nav_left = rail.left();
        let nav_scale = steam_layout.map_or(s, |layout| layout.rail_scale);
        let nav_h = steam_layout.map_or_else(
            || (64.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX),
            |layout| layout.rail_row_height(ui.ctx().pixels_per_point()),
        );
        let nav_gap = if steam_skin { 0.0 } else { 6.0 * s };
        let nav_area = steam_layout.map_or_else(|| Rect::from_min_max(
            pos2(nav_left - 8.0 * s, body_top - 6.0 * s),
            pos2(rail.right() + 8.0 * s, f.view.bottom() - 6.0 * s),
        ).intersect(f.view), |layout| layout.list);

        // A shortcut opens with no current ID. Focus::end assigns the preferred
        // section after painting, so position the rail before its first hit test.
        let opening = bp.focus.current.is_none();
        let reference_rail_icons = steam_skin && !bp.in_game();
        let order: Vec<_> = if reference_rail_icons {
            steam_theme_nav::launcher_rail_entries().map(|entry| gap1a::reference_slot(entry, semantic_rows)).collect()
        } else if steam_skin {
            steam_theme_nav::rail_entries().map(|entry| gap1a::reference_slot(entry, semantic_rows)).collect()
        } else {
            (0..list.len()).filter(|&section| section != ACCESSIBILITY && !is_new_local_steam_category(section))
                .map(steam_theme_nav::RailEntry::Live).collect()
        };
        let (nav_slots, nav_extent) = if reference_rail_icons {
            steam_theme_nav::layout_launcher_rail_rows(order, nav_h, nav_scale)
        } else {
            steam_theme_nav::layout_rail_rows(
                order, nav_h, nav_gap, if steam_skin { 16.0 * nav_scale } else { 0.0 },
            )
        };
        let nav_clip = nav_area.intersect(ui.clip_rect());
        let nav_wheel = if !skin_overlay && ui.rect_contains_pointer(nav_clip) {
            ui.input(|i| i.smooth_scroll_delta.y)
        } else {
            0.0
        };
        let (followed_section, manual, navigating) = rail_follow_intent(
            &bp.focus, bp.settings.section, list.len(), reference_rail_icons, nav_wheel,
        );
        let followed_index = followed_section.and_then(|section|
            nav_slots.iter().position(|slot| slot.entry.section() == Some(section)));
        let followed = followed_section.zip(followed_index).map(|(section, index)| {
            let slot = nav_slots[index];
            (nav_id(section), slot.top, slot.top + slot.height)
        });
        let nav_active = !skin_overlay && (!reference_rail_icons || nav_clip.is_positive());
        let nav_reveal = if nav_active {
            follow_row(&mut bp.settings.nav_paused, followed, manual, navigating)
        } else {
            None
        };
        let (nav_top, nav_view) = if reference_rail_icons && nav_clip.is_positive() {
            launcher_rail_view(nav_clip, nav_h, nav_scale)
        } else {
            (body_top, nav_area.height() - 8.0 * nav_scale)
        };
        let nsc = bp.scroller("nav");
        // A directional edge may retarget and even finish the reveal below
        // before rows are registered. Retain the aperture the user acted on.
        let input_nav_pos = nsc.pos;
        if nav_active {
            nsc.target -= nav_wheel;
            if let Some((a, b)) = nav_reveal {
                let margin = 16.0 * s;
                let end = if reference_rail_icons && let Some(index) = followed_index {
                    launcher_rail_context_end(&nav_slots, index, nav_view, margin)
                } else { b };
                nsc.reveal(a, end, nav_view, margin);
            }
            let tail_pad = if steam_skin { 40.0 * s } else { 0.0 };
            nsc.clamp(nav_extent + tail_pad, nav_view);
            if opening || reduced_motion {
                nsc.pos = nsc.target;
            }
            nsc.step(ui);
        }
        let nav_pos = nsc.pos;
        let mut nav_child = ui.new_child(egui::UiBuilder::new().max_rect(nav_area));
        nav_child.set_clip_rect(nav_clip);
        let np = nav_child.painter().clone();
        let auto_live = ordinary_auto_rail && reference_rail_icons && nav_active
            && nav_child.is_enabled() && nav_child.is_visible()
            && crate::bigpicture::handoff::focused(nav_child.ctx());
        let blocked = auto_rail_contact_blocked(&nav_child, auto_live.then_some(bp.page_focus_epoch),
            nav_clip, nav_slots.iter().filter_map(|slot| {
                let id = nav_id(slot.entry.section()?);
                let row = crate::bigpicture::steam_ui::settings_paint::rail_row(
                    rail, nav_top + (slot.top - nav_pos), slot.height);
                launcher_hit_clip(row, nav_clip).is_positive().then_some((id, row))
            }));
        if blocked && reference_rail_icons && require_whole_entry {
            // Only a contact captured by this rail can reach here. Preserve
            // real hit registration and the independent controller modality.
            bp.focus.retire_drawer_pointer_for_repaint();
        }
        let rail_reader_allowed = reference_rail_icons
            && nav_active
            && rail_reader_host_allowed(
                bp,
                nav_child.ctx(),
                f.app.demo,
                f.app.exiting,
                f.app.overlay.is_visible(),
            );
        let mut enter_rows = false;
        let mut right_admitted = false;
        let mut reveal_only = None;
        for (slot_index, slot) in nav_slots.iter().copied().enumerate() {
            let r = crate::bigpicture::steam_ui::settings_paint::rail_row(
                rail, nav_top + (slot.top - nav_pos), slot.height);
            let Some(i) = slot.entry.section() else {
                if slot.entry == steam_theme_nav::RailEntry::Divider {
                    steam_skin_settings::paint_settings_rail_divider(
                        &np,
                        r,
                        nav_scale,
                        reference_rail_icons.then_some(f.view.width()),
                    );
                } else if let Some(names) = slot.entry.unavailable_label() {
                    paint_unavailable_settings_category(&np, r, names, nav_scale, f.view.width());
                }
                continue; // paint-only; no navigation ID, hit target or action
            };
            let (icon, label) = &list[i];
            let id = nav_id(i);
            let hit_clip = if reference_rail_icons {
                if nav_active { launcher_hit_clip(r, nav_clip) } else { Rect::NOTHING }
            } else {
                nav_clip
            };
            let (hit, changed) = bp.hit_settings_category_at(&nav_child, id, r, hit_clip, i, auto_live);
            if changed {
                bp.settings.reset_themes_navigation();
                bp.settings.confirm_until = 0.0;
                bp.settings.signout_guard = None;
                bp.settings.eject_confirm = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    bp.settings.wifi_modal = None;
                }
                bp.settings.last_row_index = None;
                let sc = bp.scroller("rows");
                sc.pos = 0.0;
                sc.target = 0.0;
            }
            let on = bp.settings.section == i;
            if steam_skin {
                let cat = section_to_steam_category(i);
                let lang = i18n::language();
                steam_skin_settings::paint_settings_rail_row_with_reference(
                    &np,
                    r,
                    cat,
                    lang,
                    steam_skin_settings::SettingsRailRowState {
                        selected: on,
                        focused: hit.focused,
                        launcher_reference_icons: reference_rail_icons,
                    },
                    nav_scale,
                    f.view.width(),
                    steam_layout.is_some_and(|layout| layout.calibrated_rail),
                );
                offer_public_rail_reader_label(
                    bp,
                    &nav_child,
                    np.clip_rect(),
                    id,
                    i,
                    cat,
                    lang,
                    r,
                    hit_clip,
                    hit.focused,
                    on,
                    rail_reader_allowed,
                );
            } else {
                let fill = if on {
                    f.t.accent.gamma_multiply(0.32 + 0.2 * hit.glow)
                } else {
                    w::mix(Color32::TRANSPARENT, Color32::from_white_alpha(22), hit.glow)
                };
                np.rect_filled(r, paint::radius(12.0 * s), fill);
                let c = if on { f.t.text } else { f.t.text_dim };
                np.text(pos2(r.left() + 34.0 * s, r.center().y), Align2::CENTER_CENTER, *icon, w::font(25.0 * s), c);
                paint::line(
                    &np,
                    pos2(r.left() + 64.0 * s, r.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    w::font_semibold(21.0 * s),
                    c,
                    (r.width() - 74.0 * s).max(40.0),
                );
                if hit.focused {
                    bp.focus.ring_around_clipped(r, 12.0 * s, nav_clip);
                }
            }
            if reference_rail_icons && require_whole_entry {
                // The logical Focus item remains a D-pad target, but an A
                // edge or an explicit Right may enter only its exact, wholly
                // painted row in this pass. A scrollable fragment is reveal-only.
                let right = right_source == Some(id) && hit.focused;
                if hit.focused && (hit.activated || right) {
                    let input_row = crate::bigpicture::steam_ui::settings_paint::rail_row(
                        rail, nav_top + (slot.top - input_nav_pos), slot.height);
                    if launcher_hit_clip(input_row, nav_clip).is_positive()
                        && hit_clip.is_positive() && nav_child.is_enabled() && nav_child.is_visible()
                        && crate::bigpicture::handoff::focused(nav_child.ctx())
                    {
                        enter_rows |= hit.activated;
                        right_admitted |= right;
                    } else if nav_active {
                        reveal_only = Some((slot_index, id));
                    }
                }
            } else {
                enter_rows |= hit.activated;
            }
        }
        right_admitted &= right_source == bp.focus.current;
        if let Some((index, id)) = reveal_only.filter(|(_, id)| bp.focus.current == Some(*id)) {
            // Consume the original activation, including an A+Right mixed
            // edge. Retarget the *same* actual slot after painting, never
            // resurrect an entry when its scroll animation finishes.
            bp.focus.take_press();
            bp.settings.nav_paused = None;
            let slot = nav_slots[index];
            debug_assert_eq!(slot.entry.section().map(nav_id), Some(id));
            let margin = 16.0 * s;
            let end = launcher_rail_context_end(&nav_slots, index, nav_view, margin);
            let sc = bp.scroller("nav");
            sc.reveal(slot.top, end, nav_view, margin);
            sc.clamp(nav_extent + 40.0 * s, nav_view);
            if reduced_motion { sc.pos = sc.target; }
            ui.ctx().request_repaint();
            enter_rows = false;
            right_admitted = false;
        }
        bp.preferred = Some(nav_id(bp.settings.section));
        (x, width, enter_rows, right_admitted)
    }
}
