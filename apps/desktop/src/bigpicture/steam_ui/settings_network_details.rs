//! M5 Settings → Internet → Network details. All fields are projections of
//! existing cache inputs. This leaf never polls, scans, probes, connects, or
//! synchronizes; the original Internet root still owns its live controls.

use std::net::{IpAddr, Ipv4Addr};

use egui::{Id, Rangef, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::steam_ui::primitives;
use super::INTERNET;

pub(super) const ENTRY_KEY: &str = "internet-network-details";
const BACK_KEY: &str = "network-details-back";

pub(super) fn entry_id() -> Id {
    Id::unique(("bp-set-row", INTERNET, ENTRY_KEY))
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-set-row", INTERNET, BACK_KEY))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReturnFocus {
    pub row: Id,
    pub row_index: Option<usize>,
    pub scroll: f32,
    pub scroll_target: f32,
}

#[derive(Default)]
pub(super) struct Navigation {
    parent: Option<ReturnFocus>,
}

fn finite_scroll(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

impl Navigation {
    pub(super) fn is_open(&self) -> bool {
        self.parent.is_some()
    }

    /// Only the original Internet root can open the child. The caller
    /// enforces Steam skin and the existing higher-priority modal guards.
    pub(super) fn enter(
        &mut self,
        eligible_root: bool,
        row_index: Option<usize>,
        scroll: f32,
        scroll_target: f32,
    ) -> bool {
        if !eligible_root || self.is_open() {
            return false;
        }
        self.parent = Some(ReturnFocus {
            row: entry_id(),
            row_index,
            scroll: finite_scroll(scroll),
            scroll_target: finite_scroll(scroll_target),
        });
        true
    }

    pub(super) fn back(&mut self) -> Option<ReturnFocus> {
        self.parent.take()
    }

    pub(super) fn clear(&mut self) {
        self.parent = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Link {
    Connected,
    #[cfg(test)]
    Disconnected,
    #[cfg(test)]
    Connecting,
    #[cfg(test)]
    Blocked,
    #[cfg(test)]
    Unavailable,
    Unknown,
}

pub(super) struct CachedAddresses<'a> {
    pub ipv4: &'a str,
    pub gateway: &'a str,
    pub dns: &'a [String],
}

pub(super) struct CachedNetwork<'a> {
    pub link: Link,
    /// A renderer-ready label from the existing platform status snapshot.
    pub status_label: Option<&'a str>,
    /// The sanitized active SSID from SystemStatus.health, not the
    /// GENERAL.CONNECTION profile name field in WifiConnectionDetail.
    pub observed_ssid: Option<&'a str>,
    /// Unique in_use SSID in the same cached WifiSnapshot as addresses.
    /// None on a missing/ambiguous cache; never substitute a saved profile.
    pub cache_active_ssid: Option<&'a str>,
    /// Host sets true while Wi-Fi/radio is busy, loading or unavailable.
    pub cache_unsettled: bool,
    /// SSID equality alone cannot prove the same association/lease generation.
    pub address_receipt_current: bool,
    pub addresses: Option<CachedAddresses<'a>>,
    /// Existing Settings clock status or already-formatted cached diagnosis.
    pub clock_status: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Readout {
    pub key: &'static str,
    pub label: &'static str,
    pub value: String,
}

fn known_text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
}

fn ipv4(value: &str, allow_prefix: bool) -> Option<&str> {
    let value = known_text(value)?;
    let literal = if let Some((address, prefix)) = value.split_once('/') {
        if !allow_prefix || prefix.parse::<u8>().ok()? > 32 {
            return None;
        }
        address
    } else {
        value
    };
    let ip = literal.parse::<Ipv4Addr>().ok()?;
    (!ip.is_unspecified()).then_some(value)
}

fn readout(key: &'static str, label: &'static str, value: Option<&str>) -> Readout {
    Readout {
        key,
        label,
        value: value.unwrap_or_else(|| t!("Unknown")).to_owned(),
    }
}

fn project(input: &CachedNetwork<'_>) -> [Readout; 6] {
    let status = match input.link {
        Link::Connected => t!("Connected"),
        #[cfg(test)]
        Link::Disconnected => t!("Disconnected"),
        #[cfg(test)]
        Link::Connecting => t!("Connecting…"),
        #[cfg(test)]
        Link::Blocked => t!("Off"),
        #[cfg(test)]
        Link::Unavailable => t!("Adapter unavailable"),
        Link::Unknown => t!("Unknown"),
    };
    let ssid = input
        .observed_ssid
        .filter(|_| input.link == Link::Connected)
        .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control));
    // The cache lacks a lease timestamp. Do not present it as freshly probed,
    // and do not attach old addresses to a different or uncertain link.
    let routes = input
        .addresses
        .as_ref()
        .filter(|_| input.address_receipt_current && !input.cache_unsettled
            && ssid.is_some() && ssid == input.cache_active_ssid);
    let dns_values: Vec<_> = routes
        .iter()
        .flat_map(|routes| routes.dns.iter())
        .filter_map(|address| {
            let value = known_text(address)?;
            let parsed = value.parse::<IpAddr>().ok()?;
            (!parsed.is_unspecified()).then_some(value)
        })
        .take(8)
        .collect();
    let dns = (!dns_values.is_empty()).then(|| dns_values.join(", "));
    [
        readout("status", t!("Wi-Fi status"), Some(input.status_label.and_then(known_text).unwrap_or(status))),
        readout("ssid", "SSID", ssid),
        readout("ipv4", "IPv4", routes.and_then(|r| ipv4(r.ipv4, true))),
        readout("gw", "GW", routes.and_then(|r| ipv4(r.gateway, false))),
        readout("dns", "DNS", dns.as_deref()),
        readout(
            "clock",
            t!("Cold-Boot Clock Sync"),
            input.clock_status.and_then(known_text),
        ),
    ]
}

/// Measure using the same two-line budget as paint::wrapped, before registering
/// focus geometry. The scroller reveals the whole row, including its last line.
pub(super) fn wrapped_height(p: &egui::Painter, text: &str, font: egui::FontId, width: f32) -> f32 {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, egui::Color32::WHITE, width.max(1.0));
    job.wrap.max_rows = 2;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job).size().y.ceil()
}

fn info_id(key: &'static str) -> Id {
    Id::unique(("bp-settings-network-details", key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetailsAction {
    Back,
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub action: Option<DetailsAction>,
}

/// Paint only a Back row and cached facts. Readout rows register with Focus
/// for scrolling but intentionally have no action receiver.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    snapshot: &CachedNetwork<'_>,
) -> BodyResult {
    let s = primitives::sanitize_scale(scale);
    let clip = clip.intersect(ui.clip_rect());
    let active = active && ui.is_enabled();
    // clip gates pointer input only; a covered page must not consume controller A.
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let p = ui.painter().with_clip_rect(clip);
    let row = |y, height| super::settings_detail_row(span, y, height, s);
    let title = t!("Cached network details");
    let first = row(start_y, 48.0);
    let back = primitives::sp_row_action(
        ui,
        focus,
        back_id(),
        first,
        hit_clip,
        title,
        None,
        Some(icons::CARET_LEFT),
        false,
        s,
    );
    let action = (active && back.activated).then_some(DetailsAction::Back);
    let mut y = first.bottom();
    for readout in project(snapshot) {
        let width = (span.max - span.min - 24.0 * s).max(1.0);
        let label_font = w::font_medium(SpTypography::FIELD_LABEL * s);
        let value_font = w::font(SpTypography::ACTIVITY_META * s);
        let label_h = wrapped_height(&p, readout.label, label_font.clone(), width);
        let value_h = wrapped_height(&p, &readout.value, value_font.clone(), width);
        let value_top = 7.0 * s + label_h + 4.0 * s;
        let min_h: f32 = if matches!(readout.key, "dns" | "clock") { 76.0 } else { 60.0 };
        let rect = row(y, min_h.max((value_top + value_h) / s + 7.0));
        y = rect.bottom();
        let hit = focus.item(ui, info_id(readout.key), rect, hit_clip, place);
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        let painter = p.with_clip_rect(visible);
        if hit.focused {
            focus.hide_ring();
            painter.rect_filled(
                rect,
                primitives::corner_radius(4.0 * s),
                SpPalette::GREYNEUTRAL_8,
            );
        }
        let left = rect.left() + 12.0 * s;
        paint::wrapped(&painter, pos2(left, rect.top() + 7.0 * s),
            readout.label, label_font, SpPalette::FIELD_LABEL, width, 2);
        paint::wrapped(&painter, pos2(left, rect.top() + value_top),
            &readout.value, value_font, SpPalette::HIGH_EMPHASIS, width, 2);
    }
    BodyResult { next_y: y, action }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, Shape, vec2};

    use super::super::super::{BigPicture, Page};
    use super::*;

    fn fixture(dns: &[String]) -> CachedNetwork<'_> {
        CachedNetwork {
            link: Link::Connected,
            status_label: None,
            observed_ssid: Some("ExampleWiFi"),
            cache_active_ssid: Some("ExampleWiFi"),
            cache_unsettled: false,
            address_receipt_current: true,
            addresses: Some(CachedAddresses {
                ipv4: "192.0.2.27/24",
                gateway: "192.0.2.1",
                dns,
            }),
            clock_status: Some("NTP fixture status"),
        }
    }

    #[test]
    fn w27b_settings_skin_gate_and_wrapped_lines_follow_actual_width() {
        use super::super::{ActiveSkin, apply_live_skin_with_path, enter_network_details};
        let ctx = egui::Context::default();
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let mut bp = BigPicture::default();
            bp.open_settings_at(INTERNET, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, skin, None);
            bp.sync_skin_with_ctx(&ctx);
            assert_eq!(enter_network_details(&mut bp), skin.is_steam_game_mode());
        }
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let text = "网络连接与缓存状态 Network connection and cached status";
            for s in [1.0_f32, 1.5] {
                let font = w::font_medium(SpTypography::FIELD_LABEL * s);
                let single = wrapped_height(ui.painter(), text, font.clone(), 1500.0 * s);
                let wrapped = wrapped_height(ui.painter(), text, font, 92.0 * s);
                assert!(wrapped > single);
            }
        }).textures_delta.clear();
    }

    #[test]
    fn m5_network_details_keeps_genuine_snapshot_values_and_hides_unmatched_routes() {
        let dns = vec![
            "192.0.2.53".to_owned(),
            "garbage".to_owned(),
            "0.0.0.0".to_owned(),
        ];
        let mut cached = fixture(&dns);
        let fields = project(&cached);
        assert_eq!(
            fields.map(|field| field.value),
            [
                t!("Connected"),
                "ExampleWiFi",
                "192.0.2.27/24",
                "192.0.2.1",
                "192.0.2.53",
                "NTP fixture status",
            ]
        );

        cached.cache_active_ssid = Some("OldWifi");
        let fields = project(&cached);
        assert_eq!(fields[1].value, "ExampleWiFi");
        assert!(fields[2..5].iter().all(|f| f.value == t!("Unknown")));

        cached.cache_active_ssid = Some("ExampleWiFi");
        cached.address_receipt_current = false;
        assert!(project(&cached)[2..5].iter().all(|f| f.value == t!("Unknown")));
        cached.address_receipt_current = true;
        cached.cache_unsettled = true;
        assert!(
            project(&cached)[2..5]
                .iter()
                .all(|f| f.value == t!("Unknown"))
        );

        cached.cache_unsettled = false;
        for link in [
            Link::Disconnected,
            Link::Connecting,
            Link::Blocked,
            Link::Unavailable,
            Link::Unknown,
        ] {
            cached.link = link;
            let fields = project(&cached);
            assert!(fields[1..5].iter().all(|f| f.value == t!("Unknown")));
            assert_eq!(
                fields[5].value, "NTP fixture status",
                "clock data is independent"
            );
        }
        cached.link = Link::Connected;
        cached.observed_ssid = None;
        cached.clock_status = None;
        assert!(
            project(&cached)[1..6]
                .iter()
                .all(|f| f.value == t!("Unknown"))
        );
    }

    fn has_value(shape: &Shape, text: &str) -> bool {
        match shape {
            Shape::Text(g) => g.galley.job.text == text && !g.galley.elided,
            Shape::Vec(children) => children.iter().any(|child| has_value(child, text)),
            _ => false,
        }
    }

    #[test]
    fn m5_network_details_reads_in_memory_and_back_restores_real_settings_parent() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(INTERNET, 0.0);
        let mut nav = Navigation::default();
        assert!(!nav.enter(false, Some(3), 24.0, 38.0));
        assert!(nav.enter(true, Some(3), 24.0, 38.0));
        assert_eq!(bp.page(), Page::Settings);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 640.0));
        let dns = vec!["192.0.2.53".to_owned()];
        let cached = fixture(&dns);

        for (id, expected) in [
            (info_id("ipv4"), None),
            (back_id(), Some(DetailsAction::Back)),
        ] {
            let mut outcome = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, true);
                    outcome = Some(draw(
                        ui,
                        &mut bp.focus,
                        screen,
                        Rangef::new(420.0, 720.0),
                        50.0,
                        1.0,
                        true,
                        Place::Page,
                        &cached,
                    ));
                },
            );
            let painted = outcome.expect("real egui details frame");
            assert_eq!(painted.action, expected);
            assert!(painted.next_y > 50.0 && painted.next_y < screen.bottom());
            for value in [
                "ExampleWiFi",
                "192.0.2.27/24",
                "192.0.2.1",
                "192.0.2.53",
                "NTP fixture status",
            ] {
                assert!(
                    output.shapes.iter().any(|s| has_value(&s.shape, value)),
                    "missing {value}"
                );
            }
            output.textures_delta.clear();
        }
        // Candidate child interception and restoration with a real Settings
        // stack. The final host must verify this against its actual B routing.
        if let Some(return_to) = nav.back() {
            bp.focus.current = Some(return_to.row);
            bp.scroller("rows").pos = return_to.scroll;
            bp.scroller("rows").target = return_to.scroll_target;
            assert_eq!(return_to.row_index, Some(3));
        } else {
            bp.back(2.0);
        }
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(entry_id()));
        assert_eq!(bp.scroller("rows").pos, 24.0);
        assert_eq!(bp.scroller("rows").target, 38.0);
        assert!(!nav.is_open());
        assert!(nav.back().is_none());
        assert!(nav.enter(true, None, f32::NAN, f32::INFINITY));
        assert_eq!(nav.back().unwrap().scroll, 0.0);
        nav.clear();
    }
}
