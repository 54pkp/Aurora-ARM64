//! M5 Settings → Internet → Network details. All fields are projections of
//! existing cache inputs. This leaf never polls, scans, probes, connects, or
//! synchronizes; the original Internet root still owns its live controls.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
};

use egui::{Align2, Galley, Id, Painter, Rangef, Rect, Ui, pos2, text::LayoutJob};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::steam_ui::{primitives, settings_paint};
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

#[derive(Clone, Copy, Default)]
pub(super) struct CachedIpv6 {
    pub address: Option<(Ipv6Addr, u8)>,
    pub gateway: Option<Ipv6Addr>,
}

pub(super) struct CachedNetwork<'a> {
    pub link: Link,
    /// A renderer-ready label from the existing platform status snapshot.
    pub status_label: Option<&'a str>,
    /// A name allowed by the projection. None for an anonymous scoped route;
    /// never substitute a GENERAL.CONNECTION profile label.
    pub observed_ssid: Option<&'a str>,
    /// If labelled, the name of the same independently scoped receipt.
    /// None for an anonymous scoped route or a missing/ambiguous cache.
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

fn scoped_ssid<'a>(input: &CachedNetwork<'a>) -> Option<&'a str> {
    input.observed_ssid
        .filter(|_| input.link == Link::Connected && !input.cache_unsettled)
        .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
}

fn current_routes<'a, 'b>(input: &'a CachedNetwork<'b>) -> Option<&'a CachedAddresses<'b>> {
    let ssid = scoped_ssid(input);
    let anonymous = input.observed_ssid.is_none() && input.cache_active_ssid.is_none();
    input.addresses.as_ref().filter(|_| {
        input.link == Link::Connected && !input.cache_unsettled && input.address_receipt_current
            && (anonymous || (ssid.is_some() && ssid == input.cache_active_ssid))
    })
}

fn project_ipv6(input: &CachedNetwork<'_>, sample: CachedIpv6) -> [Readout; 2] {
    let admitted = current_routes(input).is_some();
    let usable = |ip: Ipv6Addr| !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback();
    let address = sample.address.filter(|&(ip, bits)| admitted && bits <= 128 && usable(ip))
        .map(|(ip, bits)| format!("{ip}/{bits}"));
    let gateway = sample.gateway.filter(|&ip| admitted && usable(ip)).map(|ip| ip.to_string());
    [
        readout("ipv6", "IPv6", address.as_deref()),
        readout("gw6", "IPv6 GW", gateway.as_deref()),
    ]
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
    let ssid = scoped_ssid(input);
    // An anonymous scoped group can still have valid routes, but cannot inherit
    // a name or strength from another observation.
    let anonymous = input.observed_ssid.is_none() && input.cache_active_ssid.is_none();
    let routes = current_routes(input);
    let label = input.status_label.and_then(known_text);
    let label = if input.cache_unsettled {
        // The upstream formatted string can include an old network name and
        // strength. Only exact non-identifying, current transition labels survive.
        label.filter(|value| [
            t!("Wi-Fi operation pending"), t!("Connecting…"),
            t!("Off"), t!("Adapter unavailable"),
        ].contains(value)).unwrap_or_else(|| t!("Unknown"))
    } else if anonymous && routes.is_some() {
        status
    } else {
        label.unwrap_or(status)
    };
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
        readout("status", t!("Wi-Fi status"), Some(label)),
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

/// The same unelided galleys determine the focused row, scroll extent and
/// paint. T scales only the fonts; V still owns padding and hit-size floors.
pub(super) struct ReadoutLayout {
    label: Arc<Galley>,
    value: Arc<Galley>,
    inset: f32,
    label_top: f32,
    value_top: f32,
}

impl ReadoutLayout {
    pub(super) fn new(p: &Painter, span: Rangef, s: f32, label: &str, value: &str) -> Self {
        let width = (span.max - span.min).max(0.0);
        let inset = (12.0 * s).min(width * 0.2);
        let width = (width - 2.0 * inset).max(1.0);
        let text = settings_paint::text_scale_factor(settings_paint::settings_text_scale_pct(p.ctx()));
        let label = p.layout_job(LayoutJob::simple(
            label.to_owned(),
            settings_paint::with_text_scale(w::font_medium(SpTypography::FIELD_LABEL * s), text),
            SpPalette::FIELD_LABEL,
            width,
        ));
        let value = p.layout_job(LayoutJob::simple(
            value.to_owned(),
            settings_paint::with_text_scale(w::font(SpTypography::ACTIVITY_META * s), text),
            SpPalette::HIGH_EMPHASIS,
            width,
        ));
        let label_top = 7.0 * s;
        let value_top = label_top + label.size().y.ceil() + 4.0 * s;
        Self {
            label,
            value,
            inset,
            label_top,
            value_top,
        }
    }

    pub(super) fn row_height(&self, min: f32, s: f32) -> f32 {
        min.max((self.value_top + self.value.size().y.ceil()) / s + 7.0)
    }

    pub(super) fn paint(&self, p: &Painter, rect: Rect) {
        let left = rect.left() + self.inset;
        for (galley, top, color) in [
            (&self.label, self.label_top, SpPalette::FIELD_LABEL),
            (&self.value, self.value_top, SpPalette::HIGH_EMPHASIS),
        ] {
            paint::line_galley(
                p,
                pos2(left, rect.top() + top),
                Align2::LEFT_TOP,
                &galley.job.text,
                Arc::clone(galley),
                color,
            );
        }
    }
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
    draw_with_ipv6(ui, focus, clip, span, start_y, scale, active, place, snapshot, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_with_ipv6(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    snapshot: &CachedNetwork<'_>,
    ipv6: Option<CachedIpv6>,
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
    let [status, ssid, ipv4, gateway, dns, clock] = project(snapshot);
    let extended = ipv6.map(|sample| project_ipv6(snapshot, sample));
    for readout in [status, ssid, ipv4, gateway].into_iter()
        .chain(extended.into_iter().flatten()).chain([dns, clock])
    {
        let layout = ReadoutLayout::new(&p, span, s, readout.label, &readout.value);
        let min_h = if matches!(readout.key, "dns" | "clock") { 76.0 } else { 60.0 };
        let rect = row(y, layout.row_height(min_h, s));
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
        layout.paint(&painter, rect);
    }
    BodyResult { next_y: y, action }
}

#[cfg(test)]
pub(super) fn check_long_cached_readout(
    id: Id,
    label: &str,
    value: &str,
    min_value_lines: usize,
    mut draw: impl FnMut(&Ui, &mut Focus, Rect, Rangef, f32, f32) -> f32,
) {
    use crate::bigpicture::{
        focus::Scroller, picture_scale, system::display_ergonomics::ViewScalePreference as V,
    };

    fn drawn_text<'a>(
        shapes: &'a [egui::epaint::ClippedShape],
        expected: &str,
    ) -> (&'a egui::epaint::TextShape, Rect) {
        shapes.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Text(text) if text.galley.job.text == expected => {
                Some((text, entry.clip_rect))
            }
            _ => None,
        }).expect("cached row actually painted the text")
    }

    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(950.0, 720.0));
    let pane = Rect::from_min_size(pos2(240.0, 20.0), egui::vec2(84.0, 104.0));
    for v in [V::Manual(1.5), V::Auto { restore: 1.5 }] {
        let ctx = egui::Context::default();
        let s = picture_scale(screen, 1.0, 1.0, None, v.effective_multiplier(), false);
        let mut prior_height = 0.0;
        for pct in [100_u8, 125, 150] {
            settings_paint::publish_native_text_scale(&ctx, pct);
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut frame = |pos: f32| {
                let origin = pane.top() - pos;
                let mut row = Rect::NOTHING;
                let mut extent = 0.0;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    extent = draw(ui, &mut focus, pane, pane.x_range(), origin, s) - origin;
                    assert_eq!(focus.current, Some(id));
                    let (bounds, place) = focus.focused().expect("same real readout focus");
                    assert_eq!(place, Place::Page);
                    row = bounds;
                });
                output.textures_delta.clear();
                (row, extent, output.shapes)
            };
            let (initial, extent, _) = frame(0.0);
            assert_eq!(initial.x_range(), pane.x_range());
            assert!(initial.height() > prior_height, "larger T must grow the narrow readout");
            prior_height = initial.height();
            let mut scroll = Scroller::default();
            let start = initial.top() - pane.top();
            let end = initial.bottom() - pane.top();
            scroll.reveal(start, end, pane.height(), 16.0 * s);
            scroll.clamp(extent, pane.height());
            assert!(scroll.target > 0.0);
            let (row, _, shown) = frame(scroll.target);
            let (heading, heading_clip) = drawn_text(&shown, label);
            let (readout, readout_clip) = drawn_text(&shown, value);
            assert_eq!(heading_clip, row.intersect(pane));
            assert_eq!(readout_clip, heading_clip);
            assert!(shown.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Rect(rect) if rect.rect == row && rect.fill == SpPalette::GREYNEUTRAL_8
            )));
            assert!(readout.galley.rows.len() >= min_value_lines);
            let mut label_bottom = row.top();
            for (text, base_font) in [(heading, SpTypography::FIELD_LABEL),
                                      (readout, SpTypography::ACTIVITY_META)] {
                assert!(!text.galley.elided);
                let font = text.galley.job.sections[0].format.font_id.size;
                assert!((font - base_font * s * f32::from(pct) / 100.0).abs() < 0.01);
                let bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(row.expand(0.5).contains_rect(bounds));
                assert!(bounds.top() + 0.5 >= label_bottom);
                label_bottom = bounds.bottom();
            }
            // The parent scrolls the full measured extent, even when one row
            // is taller than the viewport. It can display the uncropped tail
            // without changing the focused item or fabricating a second row.
            scroll.target = end - pane.height();
            scroll.clamp(extent, pane.height());
            let (tail_row, _, tail) = frame(scroll.target);
            let (last, clip) = drawn_text(&tail, value);
            let bottom = last.pos.y + last.galley.rect.bottom();
            assert_eq!(clip, tail_row.intersect(pane));
            assert!(bottom > clip.top() && bottom <= clip.bottom() + 0.5);
        }
    }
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
        use super::super::{ActiveSkin, enter_network_details};
        let ctx = egui::Context::default();
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let mut bp = BigPicture::default();
            bp.open_settings_at(INTERNET, 0.0);
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            assert_eq!(enter_network_details(&mut bp), skin.is_steam_game_mode());
        }
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let text = "网络连接与缓存状态 Network connection and cached status";
            for s in [1.0_f32, 1.5] {
                let measure = |width| {
                    ReadoutLayout::new(ui.painter(), Rangef::new(0.0, width), s, text, "")
                        .label.size().y
                };
                assert!(measure(92.0 * s) > measure(1500.0 * s));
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

    #[test]
    fn w40_anonymous_scoped_route_does_not_inherit_hotspot_label_or_signal() {
        let long = "2001:db8:ffff:abcf:1234:5678:9abc:def0";
        let dns = vec![long.to_owned()];
        let mut cached = fixture(&dns);
        cached.observed_ssid = None;
        cached.cache_active_ssid = None;
        cached.status_label = Some("Connected · Previous Hotspot (84%)");
        cached.addresses = Some(CachedAddresses { ipv4: "", gateway: "", dns: &dns });
        let readout = project(&cached);
        assert_eq!(readout[0].value, t!("Connected"));
        assert_eq!(readout[1].value, t!("Unknown"));
        assert_eq!(readout[2].value, t!("Unknown"));
        assert_eq!(readout[3].value, t!("Unknown"));
        assert_eq!(readout[4].value, long);

        cached.observed_ssid = Some("Same name");
        cached.cache_active_ssid = Some("Same name");
        cached.address_receipt_current = false;
        assert_eq!(project(&cached)[4].value, t!("Unknown"));
        cached.address_receipt_current = true;
        cached.cache_unsettled = true;
        let during_transition = project(&cached);
        assert!(during_transition[..5].iter().all(|field| field.value == t!("Unknown")));
        cached.status_label = Some(t!("Wi-Fi operation pending"));
        assert_eq!(project(&cached)[0].value, t!("Wi-Fi operation pending"));
    }

    #[test]
    fn w34_long_dns_uses_native_t_and_paints_to_the_end_of_its_focused_row() {
        let dns: Vec<_> = (1..=8).map(|i| format!("2001:db8:ffff:abcf:1234:5678:9abc:{i:04x}")).collect();
        let value = dns.join(", ");
        let cached = fixture(&dns);
        assert_eq!(project(&cached)[4].value, value);
        check_long_cached_readout(info_id("dns"), "DNS", &value, 3, |ui, focus, pane, span, origin, s| {
            let body = draw(ui, focus, pane, span, origin, s, true, Place::Page, &cached);
            assert_eq!(body.action, None);
            body.next_y
        });
    }

    #[test]
    fn w37_full_length_unbroken_ssid_keeps_real_focus_and_scrollable_tail() {
        // 32 ASCII bytes, no real network identity or connection operation.
        let ssid = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        let dns = Vec::new();
        let mut cached = fixture(&dns);
        cached.observed_ssid = Some(ssid);
        cached.cache_active_ssid = Some(ssid);
        assert_eq!(project(&cached)[1].value, ssid);
        check_long_cached_readout(info_id("ssid"), "SSID", ssid, 3, |ui, focus, pane, span, origin, s| {
            let body = draw(ui, focus, pane, span, origin, s, true, Place::Page, &cached);
            assert_eq!(body.action, None);
            body.next_y
        });
    }

    #[test]
    fn w41_ipv6_is_independent_of_ipv4_but_never_outlives_the_group() {
        let dns = Vec::new();
        let mut input = fixture(&dns);
        input.addresses = Some(CachedAddresses { ipv4: "", gateway: "", dns: &dns });
        let ip = CachedIpv6 {
            address: Some(("2001:db8:ffff:abcf:1234:5678:9abc:def0".parse().unwrap(), 128)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        assert_eq!(project(&input)[2].value, t!("Unknown"));
        assert_eq!(project_ipv6(&input, ip)[0].value, "2001:db8:ffff:abcf:1234:5678:9abc:def0/128");
        assert_eq!(project_ipv6(&input, ip)[1].value, "fe80::1");

        input.cache_active_ssid = Some("Other AP");
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
        input.cache_active_ssid = input.observed_ssid;
        input.address_receipt_current = false;
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
        input.address_receipt_current = true;
        input.cache_unsettled = true;
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
    }

    #[test]
    fn w41_full_ipv6_cidr_wraps_with_read_only_focus_and_a_scrollable_tail() {
        let value = "2001:db8:ffff:abcf:1234:5678:9abc:def0/128";
        let dns = Vec::new();
        let input = fixture(&dns);
        let ip = CachedIpv6 {
            address: Some(("2001:db8:ffff:abcf:1234:5678:9abc:def0".parse().unwrap(), 128)),
            gateway: None,
        };
        check_long_cached_readout(info_id("ipv6"), "IPv6", value, 2, |ui, focus, pane, span, origin, s| {
            let body = draw_with_ipv6(ui, focus, pane, span, origin, s, true, Place::Page, &input, Some(ip));
            assert_eq!(body.action, None);
            body.next_y
        });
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
