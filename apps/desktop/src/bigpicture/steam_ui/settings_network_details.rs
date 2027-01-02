//! M5 Settings → Internet → Network details. All fields are projections of
//! existing cache inputs. This leaf never polls, scans, probes, connects, or
//! synchronizes; the original Internet root still owns its live controls.

use std::{
    borrow::Cow,
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
};

use egui::{Align2, Galley, Id, Painter, Rangef, Rect, Ui, pos2, text::LayoutJob};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::system::net_diag::{
    EthernetReachability, EthernetReadback, EthernetStatus, WifiLinkRates,
};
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

/// A leaf owns only a presented body in its current visit. Egui resolves a
/// pointer down using the preceding paint, so a covered/reopened/resized body
/// must not inherit that contact or its release. No input outside this UI.
#[derive(Default)]
struct LeafScroll {
    presented: Option<(egui::ViewportId, u64, Rect)>,
    retired_contact: bool,
    contact: Option<ScrollContact>,
    lost_contact: bool,
    aggregate_detached: bool,
    dragging: bool,
    manual_frame: bool,
    block_frame: bool,
}

// Winit sends each identified touch first, followed (only for its pointer
// touch) by compatibility pointer events. Advance a single owner in order;
// egui's aggregate press_origin is shared even with non-primary buttons.
type Finger = (egui::TouchDeviceId, egui::TouchId);

#[derive(Clone, Copy)]
struct ScrollContact {
    finger: Option<Finger>,
    last: egui::Pos2,
}

#[derive(Default)]
struct ContactFrame {
    dy: f32,
    began: bool,
    end: Option<egui::Pos2>,
    cancelled: bool,
    rejected_successor: bool,
    outside: bool,
}

enum ContactEdge {
    Down(ScrollContact),
    Move(ScrollContact),
    Up(ScrollContact),
    Cancel,
}

fn scroll_contact_frame(
    owner: &mut Option<ScrollContact>, mut events: &[egui::Event], visible: Rect,
) -> ContactFrame {
    use egui::{Event, PointerButton::Primary, TouchPhase};
    let mut sample = ContactFrame::default();
    let mut projected_owner_end = false;
    while let Some((event, rest)) = events.split_first() {
        events = rest;
        let edge = match *event {
            Event::Touch { device_id, id, phase, pos, .. } => {
                let contact = ScrollContact { finger: Some((device_id, id)), last: pos };
                match phase {
                    TouchPhase::Start => {
                        // Only the finger actually projected onto primary can
                        // acquire this body. Other fingers do not reset it.
                        if let [Event::PointerMoved(at), Event::PointerButton {
                            pos: down, button: Primary, pressed: true, ..
                        }, tail @ ..] = events
                            && *at == pos && *down == pos
                        {
                            events = tail;
                            ContactEdge::Down(contact)
                        } else { continue; }
                    }
                    TouchPhase::Move => {
                        if let [Event::PointerMoved(at), tail @ ..] = events && *at == pos {
                            events = tail;
                        }
                        ContactEdge::Move(contact)
                    }
                    TouchPhase::End => {
                        // Winit's projected up can carry its cached cursor
                        // position, not this native terminal position.
                        if let [Event::PointerButton { button: Primary, pressed: false, .. },
                            Event::PointerGone, tail @ ..] = events
                        {
                            events = tail;
                            projected_owner_end |= owner.is_some_and(|old| old.finger == contact.finger);
                        }
                        ContactEdge::Up(contact)
                    }
                    TouchPhase::Cancel => {
                        if owner.is_some_and(|old| old.finger == contact.finger) {
                            ContactEdge::Cancel
                        } else { continue; }
                    }
                }
            }
            Event::PointerButton { pos, button: Primary, pressed, .. } => {
                let contact = ScrollContact { finger: None, last: pos };
                if pressed { ContactEdge::Down(contact) } else { ContactEdge::Up(contact) }
            }
            Event::PointerMoved(pos) => ContactEdge::Move(ScrollContact { finger: None, last: pos }),
            Event::PointerGone if owner.is_some() => ContactEdge::Cancel,
            _ => continue,
        };
        match edge {
            ContactEdge::Down(at) if owner.is_none() && sample.end.is_none() => {
                if !visible.contains(at.last) { sample.outside = true; break; }
                *owner = Some(at);
                sample.began = true;
            }
            ContactEdge::Down(at) if sample.end.is_some() && projected_owner_end && at.finger.is_some() => {
                // The admitted finger already ended, including its compatibility up/gone.
                // Fence the next projection and its motion without cancelling that receipt.
                sample.rejected_successor = true;
                break;
            }
            ContactEdge::Down(_) | ContactEdge::Cancel => {
                // No witnessed handoff: never join two gestures in the same batch.
                *owner = None;
                sample.cancelled = true;
                break;
            }
            ContactEdge::Move(at) | ContactEdge::Up(at) => {
                let Some(old) = *owner else { continue };
                if old.finger != at.finger { continue; }
                if !visible.contains(at.last) {
                    *owner = None;
                    sample.outside = true;
                    break;
                }
                sample.dy += at.last.y - old.last.y;
                if matches!(edge, ContactEdge::Up(_)) {
                    sample.end = Some(at.last);
                    *owner = None;
                } else { *owner = Some(at); }
            }
        }
    }
    sample
}

#[derive(Default)]
pub(super) struct LeafScrollSample {
    pub interactive: bool,
    pub delta: f32,
    pub drag: Option<f32>,
    pub manual: bool,
    pub block_actions: bool,
}

#[derive(Default)]
pub(super) struct Navigation {
    scroll: LeafScroll,
    parent: Option<ReturnFocus>,
    visit: Option<(u64,u64)>,
    opened_at: Option<std::time::Instant>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    connected_origin: Option<super::system::WifiDetailsOrigin>,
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
        self.opened_at = Some(std::time::Instant::now());
        self.scroll = LeafScroll::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.connected_origin = None; }
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn enter_connected(&mut self, row: Id, origin: super::system::WifiDetailsOrigin,
        scroll: f32, scroll_target: f32,
    ) -> bool {
        if !self.enter(true, None, scroll, scroll_target) { return false; }
        if let Some(parent) = &mut self.parent { parent.row = row; }
        self.connected_origin = Some(origin);
        true
    }

    pub(super) fn has_connected_origin(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.connected_origin.is_some() }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { false }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn take_connected_return(&mut self) -> Option<super::system::WifiDetailsOrigin> {
        if self.is_open() { return None; }
        self.connected_origin.take()
    }

    pub(super) fn bind_visit(&mut self, visit: (u64,u64)) {
        self.visit=Some(visit);
    }

    pub(super) fn current_visit(&self, visit: (u64,u64)) -> bool {
        self.visit==Some(visit)
    }

    pub(super) fn retire_scroll_body(&mut self) {
        self.scroll.presented = None;
        self.scroll.retired_contact = true;
        self.scroll.dragging = false;
        self.scroll.contact = None;
        self.scroll.lost_contact = false;
        self.scroll.aggregate_detached = false;
    }

    /// Retire the sampled contact when an in-place reflow clamps the old
    /// pose. Keep the new frame's body witness for the next independent down.
    pub(super) fn retire_rebased_scroll_contact(&mut self, ui: &Ui) {
        self.scroll.retired_contact |= ui.input(|i| i.pointer.primary_down());
        self.scroll.contact = None;
        self.scroll.lost_contact = false;
        self.scroll.aggregate_detached = false;
        self.scroll.dragging = false;
        self.scroll.manual_frame = true;
        self.scroll.block_frame = true;
    }

    pub(super) fn scroll_body(
        &mut self, ui: &Ui, body: Rect, active: bool, stick: f32,
    ) -> LeafScrollSample {
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let viewport = ctx.viewport_id();
        let (down, released, native_focused) = ui.input(|i| (
            i.pointer.primary_down(),
            i.pointer.button_released(egui::PointerButton::Primary),
            i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true)
                && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))),
        ));
        if !active || !ui.is_enabled() || !ui.is_visible() || !native_focused
            || !body.is_positive() || !body.min.x.is_finite() || !body.min.y.is_finite()
            || !body.max.x.is_finite() || !body.max.y.is_finite()
            || !self.is_open()
        {
            self.retire_scroll_body();
            return LeafScrollSample::default();
        }
        // Including the actual open stamp prevents egui from routing an
        // old visit's latched drag to a new leaf with the same semantic row.
        let id = back_id().with(("leaf-body-drag", self.visit, self.opened_at, viewport));
        let pointer_in_body = ui.rect_contains_pointer(body);
        let response = ui.interact(body, id, egui::Sense::drag());
        let key = (viewport, frame, body);
        let state = &mut self.scroll;
        if state.presented == Some(key) {
            return LeafScrollSample {
                interactive: true,
                manual: state.manual_frame, block_actions: state.block_frame,
                ..Default::default()
            };
        }
        let continuous = state.presented.is_some_and(|(v, old, rect)|
            v == viewport && frame.checked_sub(old) == Some(1) && rect == body);
        state.presented = Some(key);
        let was_dragging = state.dragging;
        if !continuous {
            state.retired_contact |= down || released || was_dragging;
            state.contact = None;
            state.lost_contact = false;
        }
        let layer = ui.layer_id();
        let clipped = body.intersect(ui.clip_rect());
        let visible = ctx.layer_transform_to_global(layer).map_or(clipped, |t| t * clipped);
        let sample = if continuous && !state.retired_contact {
            ui.input(|i| scroll_contact_frame(&mut state.contact, &i.events, visible))
        } else { ContactFrame::default() };
        if sample.began { state.lost_contact = false; }
        let lost = state.lost_contact || sample.cancelled;
        state.lost_contact = lost || sample.rejected_successor;
        let end_visible = sample.end.is_some_and(|p| ctx.layer_id_at(p) == Some(layer));
        if sample.outside || (!pointer_in_body && !end_visible && !lost) {
            state.retired_contact |= down || released || was_dragging;
            state.contact = None;
        }
        let retired = state.retired_contact;
        // egui clears the aggregate drag id for any button release, even
        // when our admitted primary is still held. Remember only this known
        // loss of the aggregate witness, never acquire a new drag this way.
        let (auxiliary_up, escape) = ui.input(|i| (
            i.events.iter().any(|e| matches!(e, egui::Event::PointerButton {
                button, pressed: false, .. } if *button != egui::PointerButton::Primary)),
            i.key_pressed(egui::Key::Escape),
        ));
        let aggregate = ctx.dragged_id();
        let detached = was_dragging && !sample.began && !escape
            && (state.aggregate_detached || auxiliary_up)
            && aggregate.is_none();
        // A released contact must have been accepted before this frame;
        // don't promote a coalesced down/move/up packet to a drag.
        let final_segment = continuous && !retired && !lost && !escape && was_dragging
            && !sample.began && end_visible && sample.dy != 0.0 && released
            // A same-frame successor can replace egui's aggregate stop witness. Only the
            // matching native End + projected up/gone above can settle the old segment.
            && (response.drag_stopped_by(egui::PointerButton::Primary) || detached || sample.rejected_successor);
        if escape {
            state.contact = None;
            state.retired_contact |= down;
        }
        state.dragging = continuous && !retired && !lost && !escape && down
            && state.contact.is_some() && pointer_in_body
            && (response.dragged_by(egui::PointerButton::Primary) || detached);
        state.aggregate_detached = state.dragging && detached;
        let drag = (state.dragging || final_segment).then(|| {
            sample.dy * ctx.layer_transform_from_global(layer).map_or(1.0, |t| t.scaling)
        }).filter(|dy| dy.is_finite());
        let block_contact = (retired || lost) && (down || released) || was_dragging || state.dragging;
        if !down {
            state.retired_contact = false;
            state.lost_contact = false;
            state.contact = None;
            state.dragging = false;
        }
        // No first/return paint consumes a stick or wheel packet from
        // the previous owner. A primary drag has priority over other axes.
        let wheel = if pointer_in_body { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        let stick = if stick.is_finite() { stick } else { 0.0 };
        let wheel = if wheel.is_finite() { wheel } else { 0.0 };
        let manual = drag.is_some() || block_contact || stick != 0.0 || wheel != 0.0;
        // Keep semantic focus during the down-to-drag arbitration. An
        // independent click still resolves normally on its unretired up.
        let block_actions = manual || down && pointer_in_body;
        let delta = if lost || (was_dragging && end_visible) { stick } else { stick - wheel };
        state.manual_frame = manual;
        state.block_frame = block_actions;
        LeafScrollSample {
            interactive: true,
            delta: if continuous && !retired && drag.is_none() && (!block_contact || lost || end_visible)
                && delta.is_finite() { delta } else { 0.0 },
            drag, manual, block_actions,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn opened_at(&self) -> Option<std::time::Instant> {
        self.opened_at
    }

    pub(super) fn back(&mut self) -> Option<ReturnFocus> {
        self.opened_at = None;
        self.scroll = LeafScroll::default();
        self.parent.take()
    }

    pub(super) fn clear(&mut self) {
        self.parent = None;
        self.visit = None;
        self.opened_at = None;
        self.scroll = LeafScroll::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.connected_origin = None; }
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
pub(super) struct CachedIpv6<'a> {
    pub address: Option<(Ipv6Addr, u8)>,
    pub gateway: Option<Ipv6Addr>,
    /// Name of the same bracketed physical Wi-Fi receipt, never a system
    /// default-route name or saved profile. Needed for link-local literals.
    pub device: Option<&'a str>,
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
    pub label: Cow<'static, str>,
    pub value: String,
}

fn known_text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
}

fn ipv4(value: &str, allow_prefix: bool) -> Option<&str> {
    // A physical wired address/gateway is held to the same host-address
    // validity as a Wi-Fi route. Merely parsing a literal does not make a
    // multicast, loopback or directed broadcast a link-owned host.
    wifi_ipv4(value, allow_prefix)
}

fn wifi_ipv4(value: &str, allow_prefix: bool) -> Option<&str> {
    let value = known_text(value)?;
    if !allow_prefix && value.contains('/') { return None; }
    super::super::system::net_diag::ipv4_host_rank(value)?;
    Some(value)
}

fn readout(key: &'static str, label: impl Into<Cow<'static, str>>, value: Option<&str>) -> Readout {
    Readout {
        key,
        label: label.into(),
        value: value.unwrap_or_else(|| t!("Unknown")).to_owned(),
    }
}

fn valid_interface(device: Option<&str>) -> Option<&str> {
    device.filter(|name| super::super::system::net_diag::is_valid_net_device(name))
}

/// (Verified interface, proved absence). Neither value means Unknown.
pub(super) type DefaultRouteDetails<T> = [(Option<T>, bool); 2];

fn default_route_readouts(routes: DefaultRouteDetails<&str>) -> [Readout; 2] {
    let label = t!("Default route");
    // Display evidence only. In particular, no default is not link-down
    // evidence and does not suppress independently verified LAN data.
    let values = routes.map(|(interface, absent)| {
        if interface.is_none() && absent { Some(t!("None")) }
        else { valid_interface(interface) }
    });
    [
        readout("default-iface4", route_label(label, "IPv4"), values[0]),
        readout("default-iface6", route_label(label, "IPv6"), values[1]),
    ]
}

fn route_label(interface: &str, label: &str) -> String {
    format!("{interface} · {label}")
}

// A short scrolling body can show this row without its interface's status.
// Carry the link kind with the field; never infer a specific adapter name.
fn route_readout(
    interface: &str,
    key: &'static str,
    label: &str,
    value: Option<&str>,
) -> Readout {
    readout(key, route_label(interface, label), value)
}

fn valid_broadcast_ssid(value: &str) -> bool {
    // Preserve exact broadcast bytes; do not trim a valid space-bearing SSID.
    !value.trim().is_empty() && value.len() <= 32 && !value.chars().any(char::is_control)
}

fn scoped_ssid<'a>(input: &CachedNetwork<'a>) -> Option<&'a str> {
    // A connected observation alone is not proof of this name. Retire the
    // SSID row along with routes, signal and rate when the group is retired.
    current_routes(input)?;
    input.observed_ssid
}

fn current_routes<'a, 'b>(input: &'a CachedNetwork<'b>) -> Option<&'a CachedAddresses<'b>> {
    let paired = match (input.observed_ssid, input.cache_active_ssid) {
        (None, None) => true, // A separately witnessed anonymous group.
        (Some(observed), Some(cached)) => observed == cached && valid_broadcast_ssid(observed),
        _ => false,
    };
    input.addresses.as_ref().filter(|_| {
        input.link == Link::Connected && !input.cache_unsettled && input.address_receipt_current
            && paired
    })
}

fn usable_ipv6(ip:Ipv6Addr)->bool{
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback() && ip.to_ipv4_mapped().is_none()
}

fn ipv6_cidr(address: Option<(Ipv6Addr, u8)>, device: Option<&str>) -> Option<String> {
    let (ip, bits) = address.filter(|&(_, bits)| bits <= 128)?;
    let scoped = ipv6_text(ip, device)?;
    Some(format!("{scoped}/{bits}"))
}

fn ipv6_text(ip: Ipv6Addr, device: Option<&str>) -> Option<String> {
    if !usable_ipv6(ip) { return None; }
    if ip.is_unicast_link_local() {
        let device = device.filter(|name| super::super::system::net_diag::is_valid_net_device(name))?;
        Some(format!("{ip}%{device}"))
    } else { Some(ip.to_string()) }
}

fn wifi_dns_text(values: &[String], device: Option<&str>) -> Option<String> {
    let values: Vec<_> = values.iter().filter_map(|value| {
        let value = known_text(value)?;
        match value.parse::<IpAddr>().ok()? {
            IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip.to_string()),
            IpAddr::V6(ip) => ipv6_text(ip, device),
            _ => None,
        }
    }).take(8).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

fn ethernet_dns_text(values: &[String], device: Option<&str>) -> Option<String> {
    let values: Vec<_> = values.iter().filter_map(|address| {
        let value = known_text(address)?;
        match value.parse::<IpAddr>().ok()? {
            IpAddr::V6(ip) if ip.is_unicast_link_local() => ipv6_text(ip, device).map(Cow::Owned),
            // Keep the supplied spelling for valid global/ULA IPv6. A
            // multicast, mapped or loopback v6 literal is not a scoped
            // physical-link resolver; do not let it consume the display cap.
            IpAddr::V6(ip) if usable_ipv6(ip) => Some(Cow::Borrowed(value)),
            // Local IPv4 resolver stubs remain legal as in Wi-Fi.
            IpAddr::V4(ip) if !ip.is_unspecified() => Some(Cow::Borrowed(value)),
            _ => None,
        }
    }).take(8).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

// A host status is presentation, not an identity receipt. Accept only its
// closed native formatting for this exact AP (with a bracketed route group)
// or the anonymous route's separately scoped proxy mode. Never reuse a
// free-form old SSID, signal or proxy after disconnection/replacement.
fn split_reachability_status(label: &str) -> Option<(&str, &str)> {
    let delimiter = format!(" · {} · {}: ", t!("Wi-Fi"), t!("Internet"));
    let (base, value) = label.rsplit_once(delimiter.as_str())?;
    [t!("Unknown"), t!("No Internet access"), t!("Captive portal"),
        t!("Limited Internet access"), t!("Connected")].contains(&value).then_some((base, value))
}

fn current_connected_status(label:&str,ssid:Option<&str>,receipt:bool)->bool{
    let label = if let Some((base, reachability)) = split_reachability_status(label) {
        if !receipt && reachability != t!("Unknown") { return false; }
        base
    } else { label };
    let connected=t!("Connected");
    if label==connected{return true;}
    if !receipt{return false;}
    let named=ssid.map(|name|format!("{connected} · {name}"));
    let matches_base=|value:&str|{
        value==connected || named.as_deref().is_some_and(|prefix|{
            value==prefix || value.strip_prefix(prefix)
                .and_then(|suffix|suffix.strip_prefix(" ("))
                .and_then(|suffix|suffix.strip_suffix("%)"))
                .is_some_and(|digits|!digits.is_empty()&&digits.bytes().all(|b|b.is_ascii_digit())
                    &&digits.parse::<u8>().is_ok_and(|signal|signal<=100))
        })
    };
    matches_base(label) || [t!("None"),t!("Automatic"),t!("Unknown")].into_iter().any(|mode|{
        let suffix=format!(" · {}: {mode}",t!("Configured proxy"));
        label.strip_suffix(suffix.as_str()).is_some_and(|base|matches_base(base))
    })
}

// A scoped network label is not independent authority. Preserve its
// reachability vocabulary, but not stale positive evidence or a claim of
// Internet connectivity without an admitted same-group usable address.
fn connected_reachability<'a>(
    input: &CachedNetwork<'_>, label: &'a str, ipv6: Option<CachedIpv6<'_>>,
) -> Cow<'a, str> {
    if input.link != Link::Connected || input.cache_unsettled
        || input.status_label.and_then(split_reachability_status).is_none() {
        return Cow::Borrowed(label);
    }
    let (base, reported) = split_reachability_status(label).unwrap_or((label, t!("Unknown")));
    let routes = current_routes(input);
    let v4 = routes.and_then(|r| wifi_ipv4(r.ipv4, true))
        .and_then(super::super::system::net_diag::ipv4_host_rank);
    let v6 = routes.and(ipv6).and_then(|sample| {
        let (ip, _) = sample.address?;
        ipv6_cidr(sample.address, sample.device)?;
        Some(if ip.segments()[0] & 0xe000 == 0x2000 { 2 }
            else if ip.is_unicast_link_local() { 0 } else { 1 })
    });
    let full = reported == t!("Connected");
    let local = reported == t!("Captive portal") || reported == t!("Limited Internet access");
    let reach = if routes.is_none() || (full && v4 != Some(1) && v6 != Some(2))
        || (local && v4.is_none() && v6.is_none()) { t!("Unknown") } else { reported };
    if split_reachability_status(label).is_some() && reach == reported {
        Cow::Borrowed(label)
    } else {
        Cow::Owned(format!("{base} · {} · {}: {reach}", t!("Wi-Fi"), t!("Internet")))
    }
}

fn project_ipv6(input: &CachedNetwork<'_>, sample: CachedIpv6<'_>) -> [Readout; 2] {
    let admitted = current_routes(input).is_some();
    let address = admitted.then(|| ipv6_cidr(sample.address, sample.device)).flatten();
    let gateway = admitted.then(|| sample.gateway.and_then(|ip| ipv6_text(ip, sample.device))).flatten();
    [
        route_readout(t!("Wi-Fi"), "ipv6", "IPv6", address.as_deref()),
        route_readout(t!("Wi-Fi"), "gw6", "IPv6 GW", gateway.as_deref()),
    ]
}

#[cfg(test)]
fn project(input: &CachedNetwork<'_>) -> [Readout; 6] { project_with_device(input, None) }

#[cfg(test)]
fn project_with_device(input: &CachedNetwork<'_>, device: Option<&str>) -> [Readout; 6] {
    project_with_family(input, device, None)
}

#[cfg(test)]
fn project_with_family(
    input: &CachedNetwork<'_>, device: Option<&str>, ipv6: Option<CachedIpv6<'_>>,
) -> [Readout; 6] {
    project_with_dns_report(input, device, ipv6, false)
}

fn project_with_dns_report(
    input: &CachedNetwork<'_>, device: Option<&str>, ipv6: Option<CachedIpv6<'_>>,
    no_dns_reported: bool,
) -> [Readout; 6] {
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
    let routes = current_routes(input);
    let label = input.status_label.filter(|value|!value.is_empty()&&!value.chars().any(char::is_control));
    let label = if input.cache_unsettled || input.link != Link::Connected {
        // The host decorates even non-connected states with Unknown reachability.
        // Recover only that exact non-identifying base; never adopt a stale Full.
        label.map(|value| match split_reachability_status(value) {
            Some((base, reach)) if reach == t!("Unknown") => base,
            _ => value,
        })
    } else { label };
    let label = if input.cache_unsettled {
        // The upstream formatted string can include an old network name and
        // strength. Only exact non-identifying, current transition labels survive.
        label.filter(|value| [
            t!("Wi-Fi operation pending"), t!("Connecting…"),
            t!("Off"), t!("Adapter unavailable"),
        ].contains(value)).unwrap_or_else(|| t!("Unknown"))
    } else if input.link==Link::Connected {
        label.filter(|value|current_connected_status(value,ssid,routes.is_some())).unwrap_or(status)
    } else {
        // The production host folds non-connected radio states into Link::Unknown
        // and supplies their exact current translated label. Never admit a prior
        // "Connected · name (RSSI)" or an unrelated/free-form status here.
        label.filter(|value|(*value==status||input.link==Link::Unknown)
            &&[t!("Disconnected"),t!("Connecting…"),t!("Off"),t!("Adapter unavailable"),
                t!("Unknown"),t!("Wi-Fi operation pending")].contains(value)).unwrap_or(status)
    };
    let label = connected_reachability(input, label, ipv6);
    let dns = routes.and_then(|routes| {
        wifi_dns_text(routes.dns, device).or_else(|| {
            (no_dns_reported && routes.dns.is_empty()).then(|| t!("Not reported").to_owned())
        })
    });
    [
        readout("status", t!("Wi-Fi status"), Some(label.as_ref())),
        readout("ssid", "SSID", ssid),
        route_readout(t!("Wi-Fi"), "ipv4", "IPv4", routes.and_then(|r| wifi_ipv4(r.ipv4, true))),
        route_readout(t!("Wi-Fi"), "gw", "GW", routes.and_then(|r| wifi_ipv4(r.gateway, false))),
        route_readout(t!("Wi-Fi"), "dns", "DNS", dns.as_deref()),
        readout(
            "clock",
            t!("Cold-Boot Clock Sync"),
            input.clock_status.and_then(known_text),
        ),
    ]
}

pub(super) fn ethernet_status(status: EthernetStatus) -> &'static str {
    match status {
        EthernetStatus::Connected => t!("Connected"),
        EthernetStatus::NoInternet => t!("Connected without Internet"),
        EthernetStatus::Disconnected => t!("Disconnected"),
        EthernetStatus::Connecting => t!("Connecting…"),
        EthernetStatus::Unknown => t!("Unknown"),
    }
}

pub(super) fn ethernet_has_link(status: EthernetStatus) -> bool {
    matches!(status, EthernetStatus::Connected | EthernetStatus::NoInternet)
}

fn ethernet_reachability_label(reachability: EthernetReachability) -> &'static str {
    match reachability {
        EthernetReachability::Unknown => t!("Unknown"),
        EthernetReachability::NoInternet => t!("No Internet access"),
        EthernetReachability::Portal => t!("Captive portal"),
        EthernetReachability::Limited => t!("Limited Internet access"),
        EthernetReachability::Full => t!("Connected"),
    }
}

/// Only the selected, same-generation Ethernet port's own usable address family
/// can authorize Portal/Limited/Full. Ambiguous multi-port links (`routes: None`)
/// or unproved addresses remain Unknown; never infer from Wi-Fi or Steam login.
fn admitted_ethernet_reachability(sample: &EthernetReadback) -> EthernetReachability {
    if !ethernet_has_link(sample.status) {
        return EthernetReachability::Unknown;
    }
    let Some(routes) = sample.routes.as_ref() else {
        return EthernetReachability::Unknown;
    };
    let device = valid_interface(routes.device.as_deref());
    let v4 = ipv4(&routes.ipv4, true)
        .and_then(super::super::system::net_diag::ipv4_host_rank);
    let v6 = routes.ipv6.filter(|&(_, bits)| bits <= 128).and_then(|(ip, _)| {
        ipv6_text(ip, device)?;
        Some(if ip.segments()[0] & 0xe000 == 0x2000 { 2 }
            else if ip.is_unicast_link_local() { 0 } else { 1 })
    });
    match routes.reachability {
        EthernetReachability::Full if v4 != Some(1) && v6 != Some(2) => {
            EthernetReachability::Unknown
        }
        EthernetReachability::Portal | EthernetReachability::Limited
            if v4.is_none() && v6.is_none() =>
        {
            EthernetReachability::Unknown
        }
        reachability => reachability,
    }
}

pub(super) fn ethernet_internet_status(sample: &EthernetReadback) -> &'static str {
    ethernet_reachability_label(admitted_ethernet_reachability(sample))
}

// Preserve exact decimal units (not Mi units or download bytes per second).
fn link_rate_text(kbps: Option<u64>) -> Option<String> {
    let kbps = kbps.filter(|rate| *rate > 0)?;
    let whole = kbps / 1_000;
    let remainder = kbps % 1_000;
    if remainder == 0 {
        Some(format!("{whole} Mbit/s"))
    } else {
        let fraction = format!("{remainder:03}");
        Some(format!("{whole}.{} Mbit/s", fraction.trim_end_matches('0')))
    }
}

fn wifi_direction_labels(lang: i18n::Lang) -> (&'static str, &'static str) {
    use i18n::Lang::*;
    match lang {
        English => ("Transmit", "Receive"),
        SimplifiedChinese => ("发送", "接收"),
        Russian => ("Передача", "Приём"),
        French => ("Émission", "Réception"),
        Spanish => ("Envío", "Recepción"),
    }
}

fn wifi_rate_readout(
    input: &CachedNetwork<'_>,
    kbps: Option<u64>,
    directional: Option<WifiLinkRates>,
) -> Readout {
    // Keep one stable read-only focus/row; do not resurrect data on a
    // disconnect, operation in flight, changed association or stale receipt.
    let value = current_routes(input).and_then(|_| {
        let legacy = link_rate_text(kbps);
        let directional = directional.unwrap_or_default();
        let (tx_label, rx_label) = wifi_direction_labels(i18n::language());
        let tx = link_rate_text(directional.tx_kbps).map(|rate| format!("{tx_label}: {rate}"));
        let rx = link_rate_text(directional.rx_kbps).map(|rate| format!("{rx_label}: {rate}"));
        match (tx, rx, legacy) {
            (Some(tx), Some(rx), _) => Some(format!("{tx} · {rx}")),
            (Some(value), None, Some(legacy)) | (None, Some(value), Some(legacy)) => {
                // The scalar has no proved direction. Keep it separately
                // under the existing link-speed label, never put it in RX/TX.
                Some(format!("{legacy} · {value}"))
            }
            (Some(value), None, None) | (None, Some(value), None) => Some(value),
            (None, None, legacy) => legacy,
        }
    });
    route_readout(t!("Wi-Fi"), "wifi-rate", t!("Link speed"), value.as_deref())
}

fn ethernet_readouts(sample: &EthernetReadback) -> Vec<Readout> {
    // The Settings host may retain a physical link observation while it
    // withdraws a pre-visit route receipt. Without a current selected route,
    // do not turn that link observation into an Internet failure in Details.
    let link_status = match (sample.status, sample.routes.is_some()) {
        (EthernetStatus::NoInternet, false) => EthernetStatus::Connected,
        (status, _) => status,
    };
    let mut rows = vec![readout("wired-status", t!("Ethernet"), Some(ethernet_status(link_status)))];
    if ethernet_has_link(sample.status) {
        // A link may have several usable ports but no single admitted route.
        // Keep its own fields explicitly Unknown rather than borrowing Wi-Fi
        // or hiding an ambiguous/missing readback. Validate both families
        // and bound DNS exactly as in the independent wireless projection.
        let routes = sample.routes.as_ref();
        let device = routes.and_then(|r| r.device.as_deref());
        let v6 = routes.and_then(|r| ipv6_cidr(r.ipv6, device));
        let gateway6 = routes.and_then(|r| r.gateway6).and_then(|ip| ipv6_text(ip, device));
        let dns = routes.and_then(|r| {
            ethernet_dns_text(&r.dns, device).or_else(||
                (r.dns.is_empty() && r.dns_report_complete).then(|| t!("Not reported").to_owned()))
        });
        let interface = t!("Ethernet");
        rows.extend([
            route_readout(interface, "wired-internet", t!("Internet"),
                Some(ethernet_internet_status(sample))),
            route_readout(interface, "wired-ipv4", "IPv4", routes.and_then(|r| ipv4(&r.ipv4, true))),
            route_readout(interface, "wired-gw4", "GW", routes.and_then(|r| ipv4(&r.gateway4, false))),
            route_readout(interface, "wired-ipv6", "IPv6", v6.as_deref()),
            route_readout(interface, "wired-gw6", "IPv6 GW", gateway6.as_deref()),
            route_readout(interface, "wired-dns", "DNS", dns.as_deref()),
            route_readout(interface, "wired-rate", t!("Link speed"),
                link_rate_text(routes.and_then(|r| r.link_rate_kbps)).as_deref()),
        ]);
    }
    rows
}

/// The lease owner comes only from the current link receipt. Independent
/// kernel defaults can contradict a cached NM default gateway for the same
/// family, but must never assign ownership to an address, DNS or link rate.
fn settle_readout_gateway(
    readout: &mut Readout,
    owner: Option<&str>,
    defaults: DefaultRouteDetails<&str>,
) {
    let family = match readout.key {
        "gw" | "wired-gw4" => 0,
        "gw6" | "wired-gw6" => 1,
        _ => return,
    };
    if super::super::system::net_diag::default_route_conflicts(owner, defaults[family]) {
        readout.value = t!("Unknown").to_owned();
    }
}

fn link_readout_owner<'a>(
    key: &str, wifi: Option<&'a str>, wired: Option<&'a str>,
) -> Option<&'a str> {
    valid_interface(match key {
        "ipv4" | "gw" | "ipv6" | "gw6" | "dns" | "wifi-rate" => wifi,
        "wired-internet" | "wired-ipv4" | "wired-gw4" | "wired-ipv6" | "wired-gw6" | "wired-dns" | "wired-rate" => wired,
        _ => None,
    })
}

fn visual_readout_label<'a>(readout: &'a Readout, owner: Option<&str>) -> Cow<'a, str> {
    match owner {
        Some(device) => Cow::Owned(format!("{} ({device})", readout.label)),
        None => Cow::Borrowed(readout.label.as_ref()),
    }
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
        let wrap = |job: LayoutJob| {
            let galley = p.layout_job(job);
            if galley.size().x > width + 0.5 {
                let mut job = (*galley.job).clone();
                job.wrap.break_anywhere = true;
                p.layout_job(job)
            } else { galley }
        };
        let label = wrap(LayoutJob::simple(
            label.to_owned(),
            settings_paint::with_text_scale(w::font_medium(SpTypography::FIELD_LABEL * s), text),
            SpPalette::FIELD_LABEL,
            width,
        ));
        let value = wrap(LayoutJob::simple(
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

    fn page_overlap(&self) -> f32 {
        self.label.rows.iter().chain(&self.value.rows)
            .map(|row| row.size.y)
            .fold(0.0, f32::max)
            .ceil() + 1.0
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

/// Cache leaves share one back-row widget: paint, pointer and controller
/// action all use the actual scroll body, not the outer Settings window.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_cached_back(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    clip: Rect,
    span: Rangef,
    top: f32,
    s: f32,
    active: bool,
    place: Place,
    title: &str,
) -> (Rect, bool) {
    let layout = measure_cached_back(ui, clip, span, s, title);
    paint_cached_back(ui, focus, id, clip, span, top, s, active, place, &layout)
}

struct CachedBackLayout {
    label: Option<Arc<Galley>>,
    caret: Option<Arc<Galley>>,
    pad: f32,
    height: f32,
}

fn measure_cached_back(ui: &Ui, clip: Rect, span: Rangef, s: f32, title: &str) -> CachedBackLayout {
    let p = ui.painter().with_clip_rect(clip);
    let width = (span.max - span.min).max(0.0);
    let pad = (14.0 * s).min(width * 0.16);
    let t_scale = settings_paint::text_scale_factor(settings_paint::settings_text_scale_pct(p.ctx()));
    let back_icon = p.layout_no_wrap(
        icons::CARET_LEFT.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s),
        egui::Color32::PLACEHOLDER,
    );
    let inner = (width - 2.0 * pad).max(1.0);
    let caret = (inner >= back_icon.size().x + 44.0 * s).then(|| Arc::clone(&back_icon));
    let text_font = settings_paint::with_text_scale(w::font(SpTypography::FIELD_LABEL * s), t_scale);
    let layout = |text: &str, available: f32| {
        let mut job = LayoutJob::simple(
            text.to_owned(), text_font.clone(), egui::Color32::PLACEHOLDER, available.max(1.0),
        );
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    let available = inner - caret.as_ref().map_or(0.0, |g| g.size().x + 8.0 * s);
    let expanded = layout(title, available);
    let text_h = caret.as_ref().map_or(expanded.size().y, |g| expanded.size().y.max(g.size().y));
    let nominal = paint::row_height(48.0_f32.max(text_h.ceil() / s + 14.0), s);
    let view_h = clip.height();
    let (label, caret, height) = if nominal > view_h
        && view_h >= paint::MIN_HIT_TARGET_PX && width >= paint::MIN_HIT_TARGET_PX
    {
        // Derive compactness from the entire body, not the current scroll
        // slice. A descriptive caption taller than the body could never
        // pass the fully-revealed Back gate. The page header names the leaf;
        // keep the full caption when it fits, otherwise label the action.
        let unsqueezed = layout(title, inner);
        let fits = |g: &Galley| g.size().x <= inner && g.size().y.ceil() <= view_h;
        let (label, caret) = if fits(&unsqueezed) {
            (Some(unsqueezed), None)
        } else {
            let short = layout(t!("Back"), inner);
            if fits(&short) { (Some(short), None) } else { (None, Some(back_icon)) }
        };
        let shown_h = label.as_ref().or(caret.as_ref()).map_or(0.0, |g| g.size().y);
        let height = (shown_h.ceil() + 4.0 * s).clamp(paint::MIN_HIT_TARGET_PX, view_h);
        (label, caret, height)
    } else {
        (Some(expanded), caret, nominal)
    };
    CachedBackLayout { label, caret, pad, height }
}

#[allow(clippy::too_many_arguments)]
fn paint_cached_back(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    clip: Rect,
    span: Rangef,
    top: f32,
    s: f32,
    active: bool,
    place: Place,
    layout: &CachedBackLayout,
) -> (Rect, bool) {
    let p = ui.painter().with_clip_rect(clip);
    let rect = Rect::from_min_max(pos2(span.min, top), pos2(span.max.max(span.min), top + layout.height));
    let shown = rect.is_positive() && clip.contains_rect(rect);
    let hit = focus.item(ui, id, rect, if active && shown { clip } else { Rect::NOTHING }, place);
    if let Some(response) = hit.response {
        let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if hit.focused {
        focus.hide_ring();
    }
    if active && hit.activated && !shown {
        // Register the true logical row even offscreen so the host can reveal it.
        // The press which revealed it must not simultaneously pop the page.
        focus.moved = true;
    }
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let p = p.with_clip_rect(visible);
        let radius = primitives::corner_radius(super::super::steam_skin::SpMetrics::RADIUS_SM * s);
        if hit.focused {
            p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8);
            if ui.ctx().data(|data| data.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)) {
                p.rect_stroke(
                    rect,
                    radius,
                    egui::Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                    egui::StrokeKind::Inside,
                );
            }
        }
        p.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            egui::Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        let color = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        let draw = |g: Arc<Galley>, x, align: Align2| {
            let point = pos2(x, rect.center().y);
            p.galley(align.anchor_size(point, g.size()).min, g, color);
        };
        if let Some(g) = &layout.label {
            draw(Arc::clone(g), rect.left() + layout.pad, Align2::LEFT_CENTER);
        }
        if let Some(g) = &layout.caret {
            draw(Arc::clone(g), rect.right() - layout.pad, Align2::RIGHT_CENTER);
        }
    }
    (rect, active && shown && hit.activated)
}

#[derive(Clone, Copy)]
struct ReadoutGeometry {
    id: Id,
    frame: u64,
    content_top: f32,
    height: f32,
    view: egui::Vec2,
    reached: bool,
    visible: bool,
}

fn reached_row(rect: Rect, clip: Rect) -> bool {
    let visible = rect.intersect(clip);
    visible.is_positive()
        && (rect.height() > clip.height() + 0.5 || visible.height() >= rect.height() - 0.5)
}

impl ReadoutGeometry {
    fn needs_reveal(self, current: Self, recover_lost_partial: bool) -> bool {
        current.frame.checked_sub(self.frame) == Some(1)
            && self.id == current.id
            && ((self.reached && !current.reached)
                || (recover_lost_partial && self.visible && !current.visible))
            && ((self.content_top - current.content_top).abs() > 0.5
                || (self.height - current.height).abs() > 0.5
                || (self.view - current.view).length_sq() > 0.25)
    }
}

/// Tell the existing owner scroller about a focused row that moved out of view
/// after wrapping or a cache transition. Pure scrolling never changes content
/// coordinates. Do not save observations or replace the semantic focus ID.
pub(super) fn reveal_reflow(
    ui: &Ui,
    focus: &mut Focus,
    page: Id,
    clip: Rect,
    origin: f32,
    focused_readout: Option<(Id, Rect)>,
) {
    reveal_reflow_inner(ui, focus, page, clip, origin, focused_readout, false, false);
}

fn reveal_reflow_inner(
    ui: &Ui,
    focus: &mut Focus,
    page: Id,
    clip: Rect,
    origin: f32,
    focused_readout: Option<(Id, Rect)>,
    recover_lost_partial: bool,
    manual_scroll: bool,
) {
    let ctx = ui.ctx();
    let key = page.with((ctx.viewport_id(), "cached-readout-geometry"));
    let current = focused_readout.filter(|(id, _)| focus.current == Some(*id))
        .map(|(id, rect)| ReadoutGeometry {
            id,
            frame: ctx.cumulative_frame_nr(),
            content_top: rect.top() - origin,
            height: rect.height(),
            view: clip.size(),
            reached: reached_row(rect, clip),
            visible: rect.intersect(clip).is_positive(),
        });
    let previous = ctx.data_mut(|data| {
        let previous = data.get_temp::<ReadoutGeometry>(key);
        if let Some(current) = current {
            data.insert_temp(key, current);
        } else {
            data.remove::<ReadoutGeometry>(key);
        }
        previous
    });
    let manual = ui.rect_contains_pointer(clip) && ui.input(|i| i.smooth_scroll_delta.y != 0.0);
    if !focus.by_pointer && !manual && !manual_scroll
        && previous.zip(current).is_some_and(|(old, new)| old.needs_reveal(new, recover_lost_partial))
    {
        focus.moved = true;
    }
}

fn info_id(key: &'static str) -> Id {
    Id::unique(("bp-settings-network-details", key))
}

fn retired_route_focus(current:Option<Id>,ipv6_present:bool,ethernet:Option<&EthernetReadback>,
    default_interfaces_present: bool)->Option<Id>{
    let current=current?;
    let is_wired_route=["wired-internet","wired-ipv4","wired-gw4","wired-ipv6","wired-gw6","wired-dns","wired-rate"]
        .into_iter().any(|key|current==info_id(key));
    if ethernet.is_none()&&(is_wired_route||current==info_id("wired-status")){
        return Some(back_id());
    }
    if is_wired_route&&ethernet.is_some_and(|sample|!ethernet_has_link(sample.status)){
        return Some(info_id("wired-status"));
    }
    if !default_interfaces_present && [info_id("default-iface4"), info_id("default-iface6")].contains(&current) {
        // Loss of independent route evidence cannot land a held A on Back.
        return Some(info_id("status"));
    }
    if !ipv6_present&&[info_id("ipv6"),info_id("gw6")].contains(&current){
        return Some(info_id("status"));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetailsAction {
    Back,
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub action: Option<DetailsAction>,
    pub readout_scroll: Option<f32>,
}

/// A controller confirm on an already revealed oversized row advances about
/// one viewport, with enough overlap to read a line crossing either edge.
/// At the end, normal reveal returns to the start of the same read-only row.
fn readout_page_scroll(rect: Rect, body: Rect, origin: f32, line_height: f32) -> Option<f32> {
    let height = body.height();
    let remaining = rect.bottom() - body.bottom();
    if !rect.intersect(body).is_positive() || height <= 0.0
        || rect.height() <= height + 0.5 || rect.top() > body.top() + 0.5
        || remaining <= 0.5
    {
        return None;
    }
    // The measured line height includes the independent accessibility text
    // scale. Geometric overlap alone can split one resolver across both pages.
    let overlap = line_height.min(height * 0.9);
    let offset = body.top() - origin + (height - overlap).min(remaining);
    offset.is_finite().then_some(offset)
}

/// Paint only a Back row and cached facts. A readout confirmation may scroll
/// its wrapped text, but cannot dispatch an operation or change focus.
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
    draw_with_ipv6(ui, focus, clip, span, start_y, scale, active, place, snapshot, None, None, None)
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
    ethernet: Option<&EthernetReadback>,
    wifi_rate_kbps: Option<u64>,
) -> BodyResult {
    draw_with_default_routes(
        ui, focus, clip, span, start_y, scale, active, place,
        snapshot, ipv6, ethernet, wifi_rate_kbps, None, None, false,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_with_default_route_interfaces(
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
    ethernet: Option<&EthernetReadback>,
    wifi_rate_kbps: Option<u64>,
    wifi_directional_rates: Option<WifiLinkRates>,
    default_interfaces: Option<[Option<&str>; 2]>,
) -> BodyResult {
    draw_with_default_routes(ui, focus, clip, span, start_y, scale, active, place, snapshot,
        ipv6, ethernet, wifi_rate_kbps, wifi_directional_rates,
        default_interfaces.map(|families| families.map(|interface| (interface, false))), false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_with_default_routes(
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
    ethernet: Option<&EthernetReadback>,
    wifi_rate_kbps: Option<u64>,
    wifi_directional_rates: Option<WifiLinkRates>,
    default_routes: Option<DefaultRouteDetails<&str>>,
    no_wifi_dns_reported: bool,
) -> BodyResult {
    draw_with_default_routes_and_scroll(ui, focus, clip, span, start_y, scale, active, place,
        snapshot, ipv6, ethernet, wifi_rate_kbps, wifi_directional_rates,
        default_routes, no_wifi_dns_reported, false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_with_default_routes_and_scroll(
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
    ethernet: Option<&EthernetReadback>,
    wifi_rate_kbps: Option<u64>,
    wifi_directional_rates: Option<WifiLinkRates>,
    default_routes: Option<DefaultRouteDetails<&str>>,
    no_wifi_dns_reported: bool,
    manual_scroll: bool,
) -> BodyResult {
    let layout = prepare_network_details(
        ui, clip, span, scale, snapshot, ipv6, ethernet, wifi_rate_kbps,
        wifi_directional_rates, default_routes, no_wifi_dns_reported,
    );
    draw_prepared_network_details(
        ui, focus, start_y, active, place, &layout, ipv6.is_some(), ethernet,
        default_routes.is_some(), manual_scroll,
    )
}

pub(super) struct NetworkDetailsLayout {
    clip: Rect,
    span: Rangef,
    s: f32,
    back: CachedBackLayout,
    rows: Vec<(Readout, ReadoutLayout, Rect)>,
    pub(super) content_height: f32,
}

/// Measure and paint the same row sequence, including wrapped values and the
/// compact Back variant, without registering preliminary hit rectangles.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_network_details(
    ui: &Ui,
    clip: Rect,
    span: Rangef,
    scale: f32,
    snapshot: &CachedNetwork<'_>,
    ipv6: Option<CachedIpv6>,
    ethernet: Option<&EthernetReadback>,
    wifi_rate_kbps: Option<u64>,
    wifi_directional_rates: Option<WifiLinkRates>,
    default_routes: Option<DefaultRouteDetails<&str>>,
    no_wifi_dns_reported: bool,
) -> NetworkDetailsLayout {
    let s = primitives::sanitize_scale(scale);
    let clip = clip.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(clip);
    let back = measure_cached_back(ui, clip, span, s, t!("Cached network details"));
    let mut y = back.height;
    let mut rows = Vec::new();
    let [status, ssid, ipv4, gateway, dns, clock] = project_with_dns_report(
        snapshot, ipv6.and_then(|sample| sample.device), ipv6, no_wifi_dns_reported,
    );
    let extended = ipv6.map(|sample| project_ipv6(snapshot, sample));
    let wifi_owner = current_routes(snapshot).and(ipv6).and_then(|sample| sample.device);
    let wired_owner = ethernet.filter(|sample| ethernet_has_link(sample.status))
        .and_then(|sample| sample.routes.as_ref()?.device.as_deref());
    let defaults = default_routes.unwrap_or_default();
    for mut readout in [status, ssid, ipv4, gateway].into_iter()
        .chain(extended.into_iter().flatten())
        .chain([dns, wifi_rate_readout(snapshot, wifi_rate_kbps, wifi_directional_rates)])
        .chain(ethernet.into_iter().flat_map(ethernet_readouts))
        .chain(default_routes.into_iter().flat_map(default_route_readouts))
        .chain([clock])
    {
        let owner = link_readout_owner(readout.key, wifi_owner, wired_owner);
        settle_readout_gateway(&mut readout, owner, defaults);
        // Keep the private interface name out of the Reader label.
        let visible_label = visual_readout_label(&readout, owner);
        let layout = ReadoutLayout::new(&p, span, s, visible_label.as_ref(), &readout.value);
        let min_h = if matches!(readout.key, "dns" | "clock" | "wired-dns") { 76.0 } else { 60.0 };
        let rect = super::settings_detail_row(span, y, layout.row_height(min_h, s), s);
        y = rect.bottom();
        rows.push((readout, layout, rect));
    }
    NetworkDetailsLayout { clip, span, s, back, rows, content_height: y }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_prepared_network_details(
    ui: &Ui,
    focus: &mut Focus,
    start_y: f32,
    active: bool,
    place: Place,
    layout: &NetworkDetailsLayout,
    ipv6_present: bool,
    ethernet: Option<&EthernetReadback>,
    defaults_present: bool,
    manual_scroll: bool,
) -> BodyResult {
    let NetworkDetailsLayout { clip, span, s, back, rows, content_height } = layout;
    let (clip, span, s) = (*clip, *span, *s);
    let active = active && ui.is_enabled();
    // clip gates pointer input only; a covered page must not consume controller A.
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    if active && let Some(target)=retired_route_focus(focus.current,ipv6_present,ethernet,defaults_present){
        // Drop the press aimed at a vanished readout; the safe fallback is
        // navigation only and does not activate Back or any network operation.
        focus.take_press();
        focus.redirect_direction(target);
    }
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let p = ui.painter().with_clip_rect(clip);
    let high_contrast = ui.ctx().data(|data| {
        data.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let (_, back) = paint_cached_back(
        ui, focus, back_id(), clip, span, start_y, s, active, place, back,
    );
    let action = back.then_some(DetailsAction::Back);
    let mut focused_readout = None;
    let mut readout_scroll = None;
    for (readout, layout, rect) in rows {
        let rect = rect.translate(egui::vec2(0.0, start_y));
        let id = info_id(readout.key);
        let hit = focus.item(ui, id, rect, hit_clip, place);
        if active && hit.focused {
            focused_readout = Some((id, rect));
            // A partly visible readout already has a hit area, so Focus
            // alone won't request a reveal. Confirm should bring its full
            // wrapped bounds into view without changing the selected row.
            if hit.activated && !clip.contains_rect(rect) {
                // Pointer scrolling is independent; only controller/keyboard
                // confirmation progressively reads the rest of a tall value.
                if !hit.response.as_ref().is_some_and(|response| response.clicked()) {
                    readout_scroll = readout_page_scroll(rect, clip, start_y, layout.page_overlap());
                }
                if readout_scroll.is_none() {
                    focus.moved = true;
                }
            }
        }
        let visible = rect.intersect(clip);
        if !visible.is_positive() {
            continue;
        }
        // Reader receives the public field name only, not SSID, addresses,
        // interface identities, DNS, route values or other private detail.
        // The final existing Reader arbiter still checks focus/scope/visibility.
        if active && hit.focused && focus.reader_visible_focus(ui.ctx()) == Some(id) {
            super::super::focus::offer_reader_label(ui.ctx(), id, true, readout.label.as_ref());
        }
        let painter = p.with_clip_rect(visible);
        if hit.focused {
            focus.hide_ring();
            let radius = primitives::corner_radius(4.0 * s);
            painter.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8);
            if high_contrast {
                painter.rect_stroke(
                    rect,
                    radius,
                    egui::Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                    egui::StrokeKind::Inside,
                );
            }
        }
        layout.paint(&painter, rect);
    }
    // A covered copy has no active focus, but it must not erase the
    // owner's geometry observation for the next active frame.
    if active {
        // An asynchronously changing lease can move a partly visible wrapped
        // route completely out of view. Keep the same read-only row reachable.
        reveal_reflow_inner(ui, focus, back_id(), clip, start_y, focused_readout, true, manual_scroll);
    }
    BodyResult { next_y: start_y + *content_height, action, readout_scroll }
}

#[cfg(test)]
pub(super) fn check_cached_back_reveal(
    id: Id,
    mut draw: impl FnMut(&Ui, &mut Focus, Rect, f32, f32, bool) -> bool,
) {
    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(720.0, 440.0));
    let pane = Rect::from_min_max(pos2(240.0, 80.0), pos2(500.0, 232.0));
    for scale in [1.0_f32, 1.25, 1.5] {
        for pct in [100_u8, 125, 150] {
            let ctx = egui::Context::default();
            settings_paint::publish_native_text_scale(&ctx, pct);
            let mut focus = Focus::default();
            focus.current = Some(id);
            for (origin, active, press, action, reveal) in [
                (pane.top() - 400.0, true, true, false, true),
                (pane.top() - 6.0, true, true, false, true),
                (pane.top(), false, true, false, false),
                (pane.top(), true, false, false, false),
                (pane.top(), true, true, true, false),
            ] {
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, press);
                    assert_eq!(draw(ui, &mut focus, pane, origin, scale, active), action);
                    assert_eq!(focus.current, Some(id));
                    assert_eq!(focus.exists(id), active);
                    assert_eq!(focus.moved, reveal);
                }));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w52_cached_back_reveals_and_activates_in_short_scaled_body() {
    crate::builtin::with_language(i18n::Lang::English, || {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(480.0, 360.0));
    let pane = Rect::from_min_size(pos2(250.0, 170.0), egui::vec2(132.0, 54.0));
    let caption = "Details of the most recent locally cached status publication".repeat(3);
    let id = back_id();
    for scale in [1.0_f32, 1.25, 1.42, 1.5] {
        for pct in [100_u8, 125, 150] {
            let ctx = egui::Context::default();
            settings_paint::publish_native_text_scale(&ctx, pct);
            let mut focus = Focus::default();
            focus.current = Some(id);
            // A partly shown row reveals; a passive copy and a body
            // below the physical touch floor cannot activate the row.
            for (clip, origin, active, press, expected) in [
                (pane, pane.top() - 8.0, true, true, false),
                (pane, pane.top(), false, true, false),
                (pane, pane.top(), true, false, false),
                (pane, pane.top(), true, true, true),
                (pane.with_max_y(pane.top() + 43.0), pane.top(), true, true, false),
            ] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, press);
                    let (rect, action) = draw_cached_back(
                        ui, &mut focus, id, clip, pane.x_range(), origin, scale, active, Place::Page, &caption,
                    );
                    assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                    assert_eq!(action, expected);
                    assert_eq!(focus.current, Some(id));
                    if expected {
                        assert!(clip.contains_rect(rect), "a full row fits once revealed");
                        assert!(!focus.moved);
                    }
                    if origin < clip.top() {
                        assert!(focus.moved, "the first A must reveal, not go Back");
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                if expected {
                    assert!(out.shapes.iter().any(|shape| match &shape.shape {
                        egui::Shape::Text(text) => !text.galley.elided
                            && (text.galley.job.text == t!("Back")
                                || text.galley.job.text == icons::CARET_LEFT),
                        _ => false,
                    }), "short viewport needs a legible Back affordance");
                }
            }
        }
    }
    });
}

#[cfg(test)]
#[test]
fn w52_cached_back_short_body_keeps_a_real_pointer_target() {
    crate::builtin::with_language(i18n::Lang::English, || {
    use egui::{Event, Modifiers, PointerButton};
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(480.0, 360.0));
    let pane = Rect::from_min_size(pos2(250.0, 170.0), egui::vec2(132.0, 54.0));
    let tiny = pane.with_max_y(pane.top() + 43.0);
    let caption = "Long descriptive cached Bluetooth overview caption".repeat(4);
    let ctx = egui::Context::default();
    settings_paint::publish_native_text_scale(&ctx, 150);
    let id = super::bluetooth_overview::back_id();
    let mut focus = Focus::default();
    let mut frame = |clip: Rect, events: Vec<Event>| {
        let mut action = false;
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            action = draw_cached_back(
                ui, &mut focus, id, clip, pane.x_range(), pane.top(), 1.5, true, Place::Page, &caption,
            ).1;
        }));
        action
    };
    assert!(!frame(pane, vec![]));
    let rect = ctx.read_response(id).expect("fully visible compact target").interact_rect;
    assert!(pane.contains_rect(rect));
    assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
    let point = rect.center();
    let click = |pressed| Event::PointerButton {
        pos: point,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    assert!(!frame(pane, vec![Event::PointerMoved(point), click(true)]));
    assert!(frame(pane, vec![click(false)]));
    assert!(!frame(tiny, vec![]));
    assert!(!frame(tiny, vec![click(true)]));
    assert!(!frame(tiny, vec![click(false)]));
    });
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
                crate::test_textures::finish_frame(&ctx, &mut output);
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

    // One real egui body, navigation visit and texture consumer for the whole sequence.
    fn owned_drag_frames() -> impl FnMut(Vec<egui::Event>, f32) -> LeafScrollSample {
        let mut nav = Navigation::default();
        assert!(nav.enter(true, None, 24.0, 38.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 360.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        move |events, stick| {
            let mut sample = LeafScrollSample::default();
            let mut out = ctx.run_ui(egui::RawInput {
                events, screen_rect: Some(screen), ..Default::default()
            }, |ui| { sample = nav.scroll_body(ui, screen, true, stick); });
            textures.finish(&mut out);
            sample
        }
    }

    fn owned_at(y: f32) -> Pos2 { egui::pos2(160.0, y) }
    fn owned_pointer_edge(y: f32, button: egui::PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: owned_at(y), button, pressed, modifiers: egui::Modifiers::NONE,
        }
    }
    fn owned_native_touch(finger: u64, phase: egui::TouchPhase, y: f32) -> egui::Event {
        egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(finger),
            phase, pos: owned_at(y), force: None,
        }
    }

    fn native_down(finger: u64, y: f32) -> Vec<egui::Event> {
        vec![owned_native_touch(finger, egui::TouchPhase::Start, y),
            egui::Event::PointerMoved(owned_at(y)), owned_pointer_edge(y, egui::PointerButton::Primary, true)]
    }

    fn native_move(finger: u64, y: f32) -> Vec<egui::Event> {
        vec![owned_native_touch(finger, egui::TouchPhase::Move, y), egui::Event::PointerMoved(owned_at(y))]
    }

    fn native_up(finger: u64, end: f32, cached: f32) -> Vec<egui::Event> {
        vec![owned_native_touch(finger, egui::TouchPhase::End, end),
            owned_pointer_edge(cached, egui::PointerButton::Primary, false), egui::Event::PointerGone]
    }

    #[test]
    fn w53_m36m_native_end_keeps_only_the_admitted_terminal_segment() {
        for (other_end, next_down) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut frame = owned_drag_frames();
            frame(vec![], 0.0);
            let mut down = native_down(1, 300.0);
            if other_end { down.push(owned_native_touch(9, egui::TouchPhase::Start, 195.0)); }
            frame(down, 0.0);
            assert_eq!(frame(native_move(1, 250.0), 0.0).drag, Some(-50.0));
            let mut batch = Vec::new();
            if other_end { batch.push(owned_native_touch(9, egui::TouchPhase::End, 190.0)); }
            batch.extend(native_up(1, 220.0, 250.0));
            if next_down { batch.extend(native_down(2, 280.0)); }
            let end = frame(batch, 0.0);
            assert_eq!((end.drag, end.delta, end.block_actions), (Some(-30.0), 0.0, true),
                "secondary end={other_end}, projected successor={next_down}");
            if next_down {
                let moved = frame(native_move(2, 260.0), 0.0);
                assert_eq!((moved.drag, moved.delta, moved.block_actions), (None, 0.0, true));
                let up = frame(native_up(2, 210.0, 260.0), 0.0);
                assert_eq!((up.drag, up.delta, up.block_actions), (None, 0.0, true));
            }
            assert_eq!(frame(vec![], 0.0).drag, None);
            frame(native_down(3, 300.0), 0.0);
            assert_eq!(frame(native_move(3, 280.0), 0.0).drag, Some(-20.0));
        }
    }

    #[test]
    fn w53_m36m_invalidated_native_end_cannot_settle_or_transfer() {
        #[derive(Clone, Copy, Debug)]
        enum Loss { Cancel, Focus, Cover, Reopen, MissingUp, Outside }
        for loss in [Loss::Cancel, Loss::Focus, Loss::Cover, Loss::Reopen, Loss::MissingUp, Loss::Outside] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 360.0));
            let mut nav = Navigation::default();
            assert!(nav.enter(true, Some(3), 24.0, 38.0));
            let mut frame = |nav: &mut Navigation, events, active| {
                let mut sample = LeafScrollSample::default();
                let mut out = ctx.run_ui(egui::RawInput {
                    events, screen_rect: Some(screen), ..Default::default()
                }, |ui| { sample = nav.scroll_body(ui, screen, active, 0.0); });
                textures.finish(&mut out);
                sample
            };
            frame(&mut nav, vec![], true);
            frame(&mut nav, native_down(1, 300.0), true);
            assert_eq!(frame(&mut nav, native_move(1, 250.0), true).drag, Some(-50.0));
            if matches!(loss, Loss::Reopen) {
                let parent = nav.back().unwrap();
                assert!(nav.enter(true, parent.row_index, parent.scroll, parent.scroll_target));
            }
            let mut batch = match loss {
                Loss::MissingUp => vec![owned_native_touch(1, egui::TouchPhase::End, 220.0)],
                Loss::Outside => native_up(1, -10.0, 250.0),
                _ => native_up(1, 220.0, 250.0),
            };
            if matches!(loss, Loss::Cancel) {
                batch.insert(0, owned_native_touch(1, egui::TouchPhase::Cancel, 250.0));
            } else if matches!(loss, Loss::Focus) {
                batch.push(egui::Event::WindowFocused(false));
            }
            batch.extend(native_down(2, 280.0));
            let end = frame(&mut nav, batch, !matches!(loss, Loss::Cover));
            assert_eq!((end.drag, end.delta), (None, 0.0), "{loss:?}");
            let moved = frame(&mut nav, native_move(2, 260.0), true);
            assert_eq!((moved.drag, moved.delta), (None, 0.0), "{loss:?}");
            let up = frame(&mut nav, native_up(2, 210.0, 260.0), true);
            assert_eq!((up.drag, up.delta), (None, 0.0), "{loss:?}");
            assert_eq!(nav.back(), Some(ReturnFocus { row: entry_id(), row_index: Some(3),
                scroll: 24.0, scroll_target: 38.0 }));
        }
    }

    #[test]
    fn w53_m36f_primary_segments_ignore_secondary_origin_and_keep_the_last_move() {
        use egui::{Event::{PointerGone, PointerMoved}, PointerButton::{Primary, Secondary}};
        let mut frame = owned_drag_frames();
        frame(vec![], 0.0);
        let held = frame(vec![PointerMoved(owned_at(300.0)),
            owned_pointer_edge(300.0, Primary, true), PointerMoved(owned_at(260.0)),
            owned_pointer_edge(260.0, Secondary, true), PointerMoved(owned_at(240.0))], 55.0);
        assert_eq!((held.drag, held.delta, held.block_actions), (Some(-60.0), 0.0, true));
        let held = frame(vec![owned_pointer_edge(240.0, Secondary, false),
            PointerMoved(owned_at(250.0))], 55.0);
        assert_eq!((held.drag, held.delta, held.block_actions), (Some(10.0), 0.0, true));
        let up = frame(vec![PointerMoved(owned_at(220.0)),
            owned_pointer_edge(220.0, Primary, false), PointerGone], 55.0);
        assert_eq!((up.drag, up.delta, up.block_actions), (Some(-30.0), 0.0, true));
        let next = frame(vec![], 55.0);
        assert_eq!((next.drag, next.delta), (None, 55.0));
        let unclaimed = frame(vec![PointerMoved(owned_at(300.0)),
            owned_pointer_edge(300.0, Primary, true), PointerMoved(owned_at(260.0)),
            owned_pointer_edge(260.0, Primary, false)], 0.0);
        assert_eq!((unclaimed.drag, unclaimed.delta), (None, 0.0));
        // In a different visit/Context no secondary release is necessary
        // to recognize the already accepted primary's final segment.
        let mut normal = owned_drag_frames();
        normal(vec![], 0.0);
        normal(vec![PointerMoved(owned_at(300.0)), owned_pointer_edge(300.0, Primary, true)], 0.0);
        assert_eq!(normal(vec![PointerMoved(owned_at(250.0))], 0.0).drag, Some(-50.0));
        let up = normal(vec![PointerMoved(owned_at(220.0)),
            owned_pointer_edge(220.0, Primary, false)], 55.0);
        assert_eq!((up.drag, up.delta, up.block_actions), (Some(-30.0), 0.0, true));
    }

    fn check_network_page_terminal_segment(native_successor: bool) {
        use super::super::system::{apply_network_transition_focus, close_network_details,
            draw_cached_network_details, enter_network_details, network_details_open};
        use egui::{Event::{PointerMoved, PointerGone}, PointerButton::{Primary, Secondary}};
        let ctx = egui::Context::default();
        ::ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 360.0));
        let dns = (1..=8).map(|i| format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{i:x}")).collect::<Vec<_>>();
        let cache = fixture(&dns);
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = INTERNET;
        bp.scroller("rows").pos = 24.0;
        bp.scroller("rows").target = 38.0;
        assert!(enter_network_details(&mut bp));
        let mut paint = |bp: &mut BigPicture, events: Vec<egui::Event>, press: bool| {
            let mut out = ctx.run_ui(egui::RawInput {
                events, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, press);
                apply_network_transition_focus(bp);
                draw_cached_network_details(bp, ui, screen, 12.0, 1.0, &cache);
            });
            textures.finish(&mut out);
        };
        paint(&mut bp, vec![], false);
        let focus = info_id("dns");
        bp.focus.current = Some(focus);
        if native_successor {
            paint(&mut bp, native_down(1, 300.0), false);
            paint(&mut bp, native_move(1, 240.0), false);
        } else {
            paint(&mut bp, vec![PointerMoved(owned_at(300.0)),
                owned_pointer_edge(300.0, Primary, true), PointerMoved(owned_at(260.0)),
                owned_pointer_edge(260.0, Secondary, true), PointerMoved(owned_at(240.0))], false);
        }
        let pose = bp.scroller("network-details");
        assert_eq!((pose.pos, pose.target), (60.0, 60.0));
        let moved = if native_successor { native_move(1, 250.0) } else {
            vec![owned_pointer_edge(240.0, Secondary, false), PointerMoved(owned_at(250.0))]
        };
        paint(&mut bp, moved, false);
        let pose = bp.scroller("network-details");
        assert_eq!((pose.pos, pose.target), (50.0, 50.0));
        let terminal = if native_successor {
            let mut packet = native_up(1, 220.0, 250.0);
            packet.extend(native_down(2, 280.0));
            packet
        } else {
            vec![PointerMoved(owned_at(220.0)), owned_pointer_edge(220.0, Primary, false), PointerGone]
        };
        paint(&mut bp, terminal, true);
        let pose = bp.scroller("network-details");
        assert_eq!((pose.pos, pose.target), (80.0, 80.0));
        if native_successor {
            for packet in [native_move(2, 260.0), native_up(2, 210.0, 260.0)] {
                paint(&mut bp, packet, true);
                let pose = bp.scroller("network-details");
                assert_eq!((pose.pos, pose.target), (80.0, 80.0));
            }
        }
        assert!(network_details_open(&bp));
        assert_eq!(bp.focus.current, Some(focus));
        let rows = bp.scroller("rows");
        assert_eq!((rows.pos, rows.target), (24.0, 38.0));
        assert!(close_network_details(&mut bp));
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(entry_id()));
        let rows = bp.scroller("rows");
        assert_eq!((rows.pos, rows.target), (24.0, 38.0));
    }

    #[test]
    fn w53_m36f_network_page_consumes_terminal_segment_without_reflowing_parent() {
        check_network_page_terminal_segment(false);
    }

    #[test]
    fn w53_m36m_network_page_settles_native_end_once_and_keeps_parent_focus_and_pose() {
        check_network_page_terminal_segment(true);
    }

    #[test]
    fn w53_m36f_touch_owner_deduplicates_projection_and_uses_native_end_position() {
        use egui::{Event::{PointerMoved, PointerGone}, PointerButton::Primary, TouchPhase::{Start, Move, End}};
        let mut frame = owned_drag_frames();
        frame(vec![], 0.0);
        frame(vec![owned_native_touch(1, Start, 300.0), PointerMoved(owned_at(300.0)),
            owned_pointer_edge(300.0, Primary, true)], 0.0);
        let moved = frame(vec![owned_native_touch(1, Move, 260.0), PointerMoved(owned_at(260.0)),
            owned_native_touch(2, Start, 180.0), owned_native_touch(2, Move, 170.0),
            owned_native_touch(1, Move, 250.0), PointerMoved(owned_at(250.0))], 55.0);
        assert_eq!((moved.drag, moved.delta, moved.block_actions), (Some(-50.0), 0.0, true));
        let up = frame(vec![owned_native_touch(1, End, 220.0),
            owned_pointer_edge(250.0, Primary, false), PointerGone], 55.0);
        assert_eq!((up.drag, up.delta, up.block_actions), (Some(-30.0), 0.0, true));
        let next = frame(vec![owned_native_touch(2, Move, 160.0),
            PointerMoved(owned_at(160.0))], 55.0);
        assert_eq!((next.drag, next.delta), (None, 55.0));
    }

    #[test]
    fn w53_m36f_cancelled_touch_or_cursor_leave_cannot_steal_the_stick() {
        use egui::{Event::{PointerGone, PointerMoved}, PointerButton::Primary, TouchPhase::{Start, Move, Cancel, End}};
        for touch in [false, true] {
            let mut frame = owned_drag_frames();
            frame(vec![], 0.0);
            let mut down = vec![PointerMoved(owned_at(300.0)), owned_pointer_edge(300.0, Primary, true)];
            if touch { down.insert(0, owned_native_touch(1, Start, 300.0)); }
            frame(down, 0.0);
            let mut held = vec![PointerMoved(owned_at(260.0))];
            if touch {
                held = vec![owned_native_touch(2, Start, 200.0),
                    owned_native_touch(1, Move, 260.0), PointerMoved(owned_at(260.0))];
            }
            assert_eq!(frame(held, 55.0).drag, Some(-40.0));
            let mut cancelled = vec![PointerGone, PointerMoved(owned_at(200.0))];
            if touch {
                cancelled = vec![owned_native_touch(1, Cancel, 260.0), PointerGone,
                    owned_native_touch(2, Move, 200.0), PointerMoved(owned_at(200.0))];
            }
            let cancelled = frame(cancelled, 55.0);
            assert_eq!((cancelled.drag, cancelled.delta, cancelled.block_actions), (None, 55.0, true));
            let mut late = vec![PointerMoved(owned_at(170.0))];
            if touch { late.insert(0, owned_native_touch(2, Move, 170.0)); }
            let late = frame(late, 35.0);
            assert_eq!((late.drag, late.delta, late.block_actions), (None, 35.0, true));
            let mut release = vec![owned_pointer_edge(170.0, Primary, false)];
            if touch {
                release.insert(0, owned_native_touch(2, End, 170.0));
                release.push(PointerGone);
            }
            let release = frame(release, 0.0);
            assert!(release.drag.is_none() && release.block_actions);
            frame(vec![PointerMoved(owned_at(300.0)), owned_pointer_edge(300.0, Primary, true)], 0.0);
            assert_eq!(frame(vec![PointerMoved(owned_at(280.0))], 0.0).drag, Some(-20.0));
        }
    }

    #[test]
    fn w53_network_repeated_contact_excludes_motion_before_press() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        let mut nav = Navigation::default();
        assert!(nav.enter(true, None, 24.0, 38.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320., 360.));
        let mut paint = |events: Vec<Event>| {
            let mut delta = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    delta = nav.scroll_body(ui, screen, true, 0.).drag;
                },
            );
            textures.finish(&mut output);
            delta
        };
        let start = pos2(160., 300.);
        let end = pos2(160., 125.);
        let edge = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let mut log = vec![];
        let _ = paint(vec![]);
        for _ in 0..3 {
            log.push(paint(vec![Event::PointerMoved(start), edge(start, true)]));
            log.push(paint(vec![Event::PointerMoved(end)]));
            log.push(paint(vec![edge(end, false)]));
        }

        assert_eq!(log[1], Some(-175.));
        assert_eq!(log[4], Some(-175.));
        assert_eq!(log[3], Some(0.));
        assert_eq!(log[6], Some(0.));
        let delta = paint(vec![
            Event::PointerMoved(start),
            edge(start, true),
            Event::PointerMoved(pos2(160., 280.)),
        ]);
        assert_eq!(delta, Some(-20.));
    }

    #[test]
    fn w51_wireless_status_rejects_old_identity_and_keeps_only_current_proxy() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns=vec!["2001:db8::53".to_owned()];
        let mut cached=fixture(&dns);
        let connected=t!("Connected");
        let named=format!("{connected} · ExampleWiFi (74%)");
        let old=format!("{connected} · OldNetwork (99%)");
        let proxy=format!("{connected} · {}: {}",t!("Configured proxy"),t!("Automatic"));
        cached.status_label=Some(&named);
        assert_eq!(project(&cached)[0].value,named);
        let invalid_signal=format!("{connected} · ExampleWiFi (101%)");
        cached.status_label=Some(&invalid_signal);
        assert_eq!(project(&cached)[0].value,connected);
        cached.status_label=Some(&old);
        assert_eq!(project(&cached)[0].value,connected);
        cached.status_label=Some(&named);
        cached.address_receipt_current=false;
        assert_eq!(project(&cached)[0].value,connected);
        cached.link=Link::Unknown;
        assert_eq!(project(&cached)[0].value,t!("Unknown"));
        cached.status_label=Some(t!("Disconnected"));
        assert_eq!(project(&cached)[0].value,t!("Disconnected"));
        cached.link=Link::Connected;
        cached.observed_ssid=None;
        cached.cache_active_ssid=None;
        cached.address_receipt_current=true;
        cached.status_label=Some(&proxy);
        assert_eq!(project(&cached)[0].value,proxy);
        cached.cache_unsettled=true;
        assert_eq!(project(&cached)[0].value,t!("Unknown"));
        assert!(project(&cached)[1..5].iter().all(|field|field.value==t!("Unknown")));
        });
    }

    #[test]
    fn w52_wifi_reachability_suffix_and_link_local_zone_are_current_group_only() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns = vec!["fe80::53".to_owned(), "2001:db8::53".to_owned()];
        let mut wifi = fixture(&dns);
        let status = format!("{} · ExampleWiFi (74%) · {}: {} · {} · {}: {}",
            t!("Connected"), t!("Configured proxy"), t!("Automatic"), t!("Wi-Fi"), t!("Internet"), t!("Connected"));
        wifi.status_label = Some(&status);
        assert_eq!(project_with_device(&wifi, Some("wlan-fixture"))[0].value, status);
        assert_eq!(project_with_device(&wifi, Some("wlan-fixture"))[4].value,
            "fe80::53%wlan-fixture, 2001:db8::53");
        let v6 = CachedIpv6 { address: Some(("fe80::17".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()), device: Some("wlan-fixture") };
        assert_eq!(project_ipv6(&wifi, v6)[0].value, "fe80::17%wlan-fixture/64");
        assert_eq!(project_ipv6(&wifi, v6)[1].value, "fe80::1%wlan-fixture");
        assert_eq!(default_route_readouts([(Some("eth-other"), false), (Some("wlan-fixture"), false)])[0].value, "eth-other");
        assert_eq!(default_route_readouts([(Some("eth-other"), false), (Some("wlan-fixture"), false)])[1].value, "wlan-fixture");
        assert_eq!(project_with_device(&wifi, None)[4].value, "2001:db8::53");
        assert!(project_ipv6(&wifi, CachedIpv6 { device: None, ..v6 }).iter().all(|r| r.value == t!("Unknown")));
        wifi.address_receipt_current = false;
        assert_eq!(project_with_device(&wifi, Some("wlan-fixture"))[0].value,
            format!("{} · {} · {}: {}", t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown")));
        assert_eq!(project_with_device(&wifi, Some("wlan-fixture"))[4].value, t!("Unknown"));
        assert!(project_ipv6(&wifi, v6).iter().all(|r| r.value == t!("Unknown")));
        wifi.address_receipt_current = true;
        wifi.cache_active_ssid = Some("another-fixture");
        assert!(project_ipv6(&wifi, v6).iter().all(|r| r.value == t!("Unknown")));
        wifi.cache_unsettled = true;
        assert_eq!(project_with_device(&wifi, Some("wlan-fixture"))[0].value, t!("Unknown"));
        });
    }

    #[test]
    fn w52_wifi_readout_preserves_connected_link_and_independent_family_recovery() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let mut wifi = fixture(&[]);
        let status = |reach: &str| format!("{} · {} · {}: {reach}", t!("Connected"), t!("Wi-Fi"), t!("Internet"));
        let reported_full = status(t!("Connected"));
        let reported_limited = status(t!("Limited Internet access"));
        let reported_none = status(t!("No Internet access"));
        let unknown = status(t!("Unknown"));
        wifi.status_label = Some(&reported_full);
        for invalid in ["", "0.0.0.0/24", "127.0.0.1/8", "224.0.0.1/24", "192.0.2.255/24"] {
            wifi.addresses.as_mut().unwrap().ipv4 = invalid;
            let fields = project(&wifi);
            assert_eq!(fields[0].value, unknown);
            assert_eq!(fields[2].value, t!("Unknown"));
        }
        wifi.status_label = Some(&reported_none);
        assert_eq!(project(&wifi)[0].value, reported_none);
        wifi.status_label = Some(&reported_limited);
        wifi.addresses.as_mut().unwrap().ipv4 = "169.254.10.2/16";
        assert_eq!(project(&wifi)[0].value, reported_limited);
        wifi.status_label = Some(&reported_full);
        assert_eq!(project(&wifi)[0].value, unknown);
        wifi.addresses.as_mut().unwrap().ipv4 = "";
        let v6 = CachedIpv6 { address: Some(("2001:db8::17".parse().unwrap(),64)),
            gateway: None, device: Some("wlan-fixture") };
        assert_eq!(project_with_family(&wifi, v6.device, Some(v6))[0].value, reported_full);
        wifi.address_receipt_current = false;
        assert_eq!(project_with_family(&wifi, v6.device, Some(v6))[0].value, unknown);
        assert_eq!(project_ipv6(&wifi, v6)[0].value, t!("Unknown"));
        wifi.address_receipt_current = true;
        wifi.addresses.as_mut().unwrap().ipv4 = "192.0.2.27/24";
        assert_eq!(project(&wifi)[0].value, reported_full);
        });
    }

    #[test]
    fn w52_roam_details_keep_portal_local_and_global_routes_independent() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns = vec!["2001:db8::53".into()];
        let mut wifi = fixture(&dns);
        let status = |reach: &str| format!("{} · ExampleWiFi (66%) · {} · {}: {reach}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"));
        let full = status(t!("Connected"));
        let portal = status(t!("Captive portal"));
        let limited = status(t!("Limited Internet access"));
        let none = status(t!("No Internet access"));
        let v6 = CachedIpv6 { address: Some(("2001:db8::17".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()), device: Some("wlan-test") };
        wifi.status_label = Some(&full);
        assert_eq!(project(&wifi)[0].value, full);
        // Same name but retired receipt during roaming: separate link from
        // Internet, lose old address/DNS/rates even with Ethernet/VPN defaults.
        wifi.address_receipt_current = false;
        assert_eq!(default_route_readouts([(Some("eth-fixture"), false), (Some("wg-fixture"), false)])[1].value, "wg-fixture");
        let wired = EthernetReadback { status: EthernetStatus::Connected, routes: None };
        assert_eq!(ethernet_readouts(&wired)[0].value, t!("Connected"));
        assert_eq!(project(&wifi)[0].value, format!("{} · {} · {}: {}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown")));
        assert_eq!(project(&wifi)[2].value, t!("Unknown"));
        assert_eq!(project(&wifi)[4].value, t!("Unknown"));
        assert_eq!(wifi_rate_readout(&wifi, Some(1000), None).value, t!("Unknown"));
        assert!(project_ipv6(&wifi, v6).iter().all(|row| row.value == t!("Unknown")));
        wifi.address_receipt_current = true;
        let routes = wifi.addresses.as_mut().unwrap();
        routes.ipv4 = "";
        routes.gateway = "";
        for reported in [&full, &portal, &limited, &none] {
            wifi.status_label = Some(reported.as_str());
            assert_eq!(project_with_family(&wifi, v6.device, Some(v6))[0].value, *reported);
            assert_eq!(project(&wifi)[2].value, t!("Unknown"));
            assert_eq!(project_ipv6(&wifi, v6)[1].value, "fe80::1%wlan-test");
        }
        let local = CachedIpv6 { address: Some(("fe80::17".parse().unwrap(), 64)), ..v6 };
        wifi.status_label = Some(&full);
        assert_ne!(project_with_family(&wifi, local.device, Some(local))[0].value, full);
        wifi.status_label = Some(&limited);
        assert_eq!(project_with_family(&wifi, local.device, Some(local))[0].value, limited);
        assert_eq!(default_route_readouts([(Some("invalid%iface"), false), (None, false)])[0].value, t!("Unknown"));
        for key in ["default-iface4", "default-iface6"] {
            assert_eq!(retired_route_focus(Some(info_id(key)), true, Some(&wired), false), Some(info_id("status")));
            assert_eq!(retired_route_focus(Some(info_id(key)), true, Some(&wired), true), None);
        }
        });
    }

    #[test]
    fn w52_m27e_detail_retires_entire_previous_group_across_same_name_reconnect() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let old_dns = vec!["192.0.2.53".to_owned(), "fe80::53".to_owned()];
        let new_dns = vec!["2001:db8:ffff:aaaa:bbbb:cccc:dddd:53".to_owned(), "fe80::54".to_owned()];
        let old = CachedIpv6 {
            device: Some("wlan-old"),
            address: Some(("2001:db8::8".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        let new = CachedIpv6 {
            device: Some("wlan-new"),
            address: Some(("2001:db8:abcd:ffff:eeee:dddd:cccc:10".parse().unwrap(), 64)),
            gateway: Some("fe80::2".parse().unwrap()),
        };
        let status = |signal, reach: &str| format!("{} · ExampleWiFi ({signal}%) · {} · {}: {reach}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"));
        let old_status = status(74, t!("No Internet access"));
        let new_status = status(26, t!("Connected"));
        let unknown = t!("Unknown");
        let mut wifi = fixture(&old_dns);
        wifi.status_label = Some(&old_status);
        assert_eq!(project_with_family(&wifi, old.device, Some(old))[0].value, old_status);
        assert_eq!(wifi_rate_readout(&wifi, Some(80_000), None).value, "80 Mbit/s");

        // The observed SSID can repeat. It cannot bring back the old failure,
        // signal, IP, gateway, resolver or speed with a retired lease.
        for link in [Link::Disconnected, Link::Connected, Link::Unknown] {
            wifi.link = link;
            wifi.address_receipt_current = false;
            let [shown, ssid, ip, gw, dns, _] = project_with_family(&wifi, old.device, Some(old));
            assert!(!shown.value.contains("ExampleWiFi") && !shown.value.contains("74%"));
            assert!(!shown.value.contains(t!("No Internet access")));
            assert!([ssid, ip, gw, dns].iter().all(|row| row.value == unknown));
            assert!(project_ipv6(&wifi, old).iter().all(|row| row.value == unknown));
            assert_eq!(wifi_rate_readout(&wifi, Some(80_000), None).value, unknown);
        }

        wifi.link = Link::Connected;
        wifi.address_receipt_current = true;
        wifi.cache_active_ssid = Some("Mismatched fixture");
        assert_eq!(project(&wifi)[1].value, unknown);
        wifi.cache_active_ssid = wifi.observed_ssid;
        wifi.status_label = Some(&new_status);
        wifi.addresses = Some(CachedAddresses { ipv4: "198.51.100.10/24", gateway: "198.51.100.1", dns: &new_dns });
        let [shown, ssid, ip, gw, dns, _] = project_with_family(&wifi, new.device, Some(new));
        assert_eq!(shown.value, new_status);
        assert_eq!(ssid.value, "ExampleWiFi");
        assert_eq!(ip.value, "198.51.100.10/24");
        assert_eq!(gw.value, "198.51.100.1");
        assert_eq!(dns.value, "2001:db8:ffff:aaaa:bbbb:cccc:dddd:53, fe80::54%wlan-new");
        assert_eq!(project_ipv6(&wifi, new)[1].value, "fe80::2%wlan-new");
        assert_eq!(wifi_rate_readout(&wifi, Some(120_000), None).value, "120 Mbit/s");
        });
    }

    #[test]
    fn w52_wifi_link_detail_renders_only_fresh_proved_directions_and_keeps_the_row() {
        let mut cached = fixture(&[]);
        let legacy = Some(866_700);
        let directional = WifiLinkRates { tx_kbps: Some(1_201_000), rx_kbps: Some(600_000) };
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let (tx, rx) = wifi_direction_labels(lang);
                let both = wifi_rate_readout(&cached, legacy, Some(directional));
                assert_eq!(both.key, "wifi-rate");
                assert_eq!(both.value, format!("{tx}: 1201 Mbit/s · {rx}: 600 Mbit/s"));
                let one = wifi_rate_readout(&cached, legacy,
                    Some(WifiLinkRates { tx_kbps: None, ..directional }));
                assert_eq!(one.key, both.key);
                assert_eq!(one.value, format!("866.7 Mbit/s · {rx}: 600 Mbit/s"));
                assert_eq!(wifi_rate_readout(&cached, legacy, Some(WifiLinkRates::default())).value,
                    "866.7 Mbit/s");
            });
        }
        cached.cache_unsettled = true;
        let retired = wifi_rate_readout(&cached, legacy, Some(directional));
        assert_eq!(retired.key, "wifi-rate");
        assert_eq!(retired.value, t!("Unknown"));
        cached.cache_unsettled = false;
        cached.observed_ssid = Some("New station");
        assert_eq!(wifi_rate_readout(&cached, legacy, Some(directional)).value, t!("Unknown"));
    }

    #[test]
    fn w52_link_rates_are_scoped_read_only_and_retire_without_stale_values() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let dns = Vec::new();
        let mut cached = fixture(&dns);
        assert_eq!(wifi_rate_readout(&cached, Some(866_700), None).value, "866.7 Mbit/s");
        assert_eq!(wifi_rate_readout(&cached, Some(1), None).value, "0.001 Mbit/s");
        assert_eq!(wifi_rate_readout(&cached, None, None).value, t!("Unknown"));
        cached.cache_active_ssid = Some("Other AP");
        assert_eq!(wifi_rate_readout(&cached, Some(866_700), None).value, t!("Unknown"));
        cached.cache_active_ssid = cached.observed_ssid;
        cached.address_receipt_current = false;
        assert_eq!(wifi_rate_readout(&cached, Some(866_700), None).value, t!("Unknown"));
        cached.address_receipt_current = true;
        cached.link = Link::Disconnected;
        assert_eq!(wifi_rate_readout(&cached, Some(866_700), None).value, t!("Unknown"));
        let wired = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes { link_rate_kbps: Some(2_500_000), ..Default::default() }),
        };
        assert_eq!(ethernet_readouts(&wired).last().unwrap().value, "2500 Mbit/s");
        let lost = EthernetReadback { status: EthernetStatus::Disconnected, ..wired.clone() };
        assert_eq!(ethernet_readouts(&lost).len(), 1);
        assert_eq!(retired_route_focus(Some(info_id("wired-rate")), true, Some(&lost), true),
            Some(info_id("wired-status")));
        assert_eq!(retired_route_focus(Some(info_id("wired-rate")), true, None, true), Some(back_id()));
        let ambiguous = EthernetReadback { routes: None, ..wired };
        assert_eq!(ethernet_readouts(&ambiguous).last().unwrap().value, t!("Unknown"));
        });
    }

    #[test]
    fn w52_m24r_invalid_link_addresses_and_resolvers_never_occupy_valid_tail() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let mut dns=vec!["ff02::1".into(),"::1".into(),"::ffff:192.0.2.4".into(),
            "::".into(),"ff05::53".into(),"::1".into(),"invalid".into(),"fe80::53%foreign".into()];
        let valid="2001:0db8:ffff:abcf:1234:5678:9abc:00ff";
        dns.extend([valid.to_owned(),"fe80::53".into(),"127.0.0.53".into()]);
        let mut wired=EthernetReadback{status:EthernetStatus::Connected,routes:Some(EthernetRoutes{
            device:Some("eth-fixture".into()),ipv4:"127.0.0.1/8".into(),gateway4:"224.0.0.1".into(),
            dns:dns.clone(),..Default::default()
        })};
        let rows=ethernet_readouts(&wired);
        assert_eq!(rows[1].key,"wired-internet");
        assert_eq!(rows[1].value,t!("Unknown"));
        assert_eq!(rows[2].value,t!("Unknown"));
        assert_eq!(rows[3].value,t!("Unknown"));
        assert_eq!(rows[6].value,format!("{valid}, fe80::53%eth-fixture, 127.0.0.53"));
        let wireless=fixture(&dns);
        let v6=CachedIpv6{device:Some("wlan-fixture"),..Default::default()};
        assert_eq!(project_with_family(&wireless,v6.device,Some(v6))[4].value,
            "2001:db8:ffff:abcf:1234:5678:9abc:ff, fe80::53%wlan-fixture, 127.0.0.53");
        wired.status=EthernetStatus::Disconnected;
        assert_eq!(ethernet_readouts(&wired).len(),1);
        });
    }

    #[test]
    fn w51_wired_routes_validate_both_families_and_rebind_only_retired_focus(){
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let invalid=EthernetReadback{status:EthernetStatus::Connected,routes:Some(EthernetRoutes{
            device: None,
            ipv4:"0.0.0.0/24".into(),gateway4:"not-an-ip".into(),
            ipv6:Some(("2001:db8::1".parse().unwrap(),129)),
            gateway6:Some("::".parse().unwrap()),
            dns:vec!["bad".into(),"::".into(),"2001:db8::53".into(),"192.0.2.53".into()],
            dns_report_complete: false,
            link_rate_kbps: None,
            reachability: EthernetReachability::Unknown,
        })};
        let fields=ethernet_readouts(&invalid);
        assert!(fields[1..6].iter().all(|field|field.value==t!("Unknown")));
        assert_eq!(fields[6].value,"2001:db8::53, 192.0.2.53");
        let ambiguous=EthernetReadback{status:EthernetStatus::NoInternet,routes:None};
        let fields=ethernet_readouts(&ambiguous);
        assert_eq!(fields.len(),8);
        // A physical link may outlive its last route receipt. Without current
        // route evidence it must not retain the old Internet-failure label.
        assert_eq!(fields[0].value,t!("Connected"));
        assert!(fields[1..].iter().all(|field|field.value==t!("Unknown")));
        let confirmed_offline = EthernetReadback {
            status: EthernetStatus::NoInternet,
            routes: Some(EthernetRoutes {
                device: Some("eth-current".into()),
                ipv4: "198.51.100.20/24".into(),
                reachability: EthernetReachability::NoInternet,
                ..Default::default()
            }),
        };
        let fields = ethernet_readouts(&confirmed_offline);
        assert_eq!(fields[0].value, t!("Connected without Internet"));
        assert_eq!(fields[1].value, t!("No Internet access"));
        assert_eq!(fields[2].value, "198.51.100.20/24");
        let stale=EthernetReadback{status:EthernetStatus::Disconnected,..invalid};
        assert_eq!(ethernet_readouts(&stale).len(),1);
        assert_eq!(retired_route_focus(Some(info_id("wired-internet")),true,Some(&stale),true),Some(info_id("wired-status")));
        assert_eq!(retired_route_focus(Some(info_id("wired-internet")),true,None,true),Some(back_id()));
        assert_eq!(retired_route_focus(Some(info_id("wired-dns")),true,Some(&stale),true),Some(info_id("wired-status")));
        assert_eq!(retired_route_focus(Some(info_id("wired-dns")),true,None,true),Some(back_id()));
        assert_eq!(retired_route_focus(Some(info_id("wired-dns")),true,Some(&ambiguous),true),None);
        assert_eq!(retired_route_focus(Some(info_id("dns")),true,None,true),None);
        assert_eq!(retired_route_focus(Some(info_id("gw6")),false,None,true),Some(info_id("status")));
        });
    }

    #[test]
    fn w51_expired_ethernet_rebind_does_not_activate_back_or_network(){
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns=Vec::new();
        let cached=fixture(&dns);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,640.0));
        let ctx=egui::Context::default();
        let mut focus=Focus::default();
        for scale in [1.0,1.25,1.42,1.5]{
            for pct in [100_u8,125,150]{
                settings_paint::publish_native_text_scale(&ctx,pct);
                focus.current=Some(info_id("wired-dns"));
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    focus.begin(ui,None,true);
                    let body=draw(ui,&mut focus,screen,Rangef::new(240.0,800.0),screen.top(),scale,true,Place::Page,&cached);
                    assert_eq!(body.action,None,"press belongs to the vanished readout, never Back");
                    assert_eq!(focus.current,Some(back_id()));
                    assert!(focus.moved);
                }));
            }
        }
        });
    }

    #[test]
    fn w52_withdrawn_default_route_cannot_activate_back(){
        crate::builtin::with_language(i18n::Lang::English, || {
        let cached=fixture(&[]);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,640.0));
        let ctx=egui::Context::default();
        let mut focus=Focus::default();
        for key in ["default-iface4","default-iface6"] {
            focus.current=Some(info_id(key));
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                focus.begin(ui,None,true);
                let body=draw(ui,&mut focus,screen,Rangef::new(240.0,800.0),screen.top(),1.42,true,Place::Page,&cached);
                assert_eq!(body.action,None,"press belongs to the vanished global route");
                assert_eq!(focus.current,Some(info_id("status")));
                assert!(focus.moved);
            }));
        }
        });
    }

    #[test]
    fn w51_wired_long_dns_wraps_in_the_same_read_only_row(){
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let dns:Vec<_>=(1..=8).map(|i|format!("2001:db8:ffff:abcf:1234:5678:9abc:{i:04x}")).collect();
        let value=dns.join(", ");
        let wired=EthernetReadback{status:EthernetStatus::Connected,routes:Some(EthernetRoutes{dns,..Default::default()})};
        let wifi_dns=Vec::new();
        let cached=fixture(&wifi_dns);
        check_long_cached_readout(info_id("wired-dns"), &route_label(t!("Ethernet"), "DNS"), &value, 3, |ui,focus,pane,span,origin,s|{
            let body=draw_with_ipv6(ui,focus,pane,span,origin,s,true,Place::Page,&cached,None,Some(&wired),None);
            assert_eq!(body.action,None);
            body.next_y
        });
        });
    }

    #[test]
    fn w49_wired_section_has_distinct_keys_and_never_uses_wireless_addresses() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let sample = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                ipv4: "198.51.100.14/24".into(),
                gateway4: "198.51.100.1".into(),
                dns: vec!["198.51.100.53".into()],
                ..Default::default()
            }),
        };
        let wired = ethernet_readouts(&sample);
        assert_eq!(wired[0].key, "wired-status");
        assert_eq!(wired[0].value, t!("Connected"));
        assert_eq!(wired[1].key, "wired-internet");
        assert_eq!(wired[1].value, t!("Unknown"));
        assert_eq!(wired[2].value, "198.51.100.14/24");
        let wifi_dns = vec!["203.0.113.53".to_owned()];
        let wifi = project(&fixture(&wifi_dns));
        assert!(wired.iter().all(|wired| wifi.iter().all(|wifi| wifi.key != wired.key)));
        assert_eq!(wifi[4].value, "203.0.113.53");
        assert_eq!(wired[6].value, "198.51.100.53");
        let stale_input = EthernetReadback { status: EthernetStatus::Disconnected, ..sample };
        let rows = ethernet_readouts(&stale_input);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, t!("Disconnected"));
        });
    }

    #[test]
    fn w52_ethernet_link_local_rows_do_not_borrow_the_wifi_or_other_wired_zone() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;

        let dns = vec!["fe80::53".to_owned(), "2001:db8::53".to_owned()];
        let wifi = fixture(&dns);
        let wireless = CachedIpv6 {
            device: Some("wlan-fixture"),
            address: Some(("fe80::17".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        assert_eq!(project_ipv6(&wifi, wireless)[0].value, "fe80::17%wlan-fixture/64");
        assert_eq!(project_ipv6(&wifi, wireless)[1].value, "fe80::1%wlan-fixture");
        assert_eq!(project_with_device(&wifi, wireless.device)[4].value,
            "fe80::53%wlan-fixture, 2001:db8::53");

        let mut wired = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                ipv4: "192.0.2.10/24".into(),
                ipv6: wireless.address,
                gateway6: wireless.gateway,
                dns: vec!["192.0.2.53".into(), "fe80::53".into(), "2001:db8::53".into(),
                    "fe80::99%wlan-fixture".into()],
                ..Default::default()
            }),
        };
        for device in ["eth-fixture", "usb-fixture"] {
            wired.routes.as_mut().unwrap().device = Some(device.into());
            let rows = ethernet_readouts(&wired);
            assert_eq!(rows[2].value, "192.0.2.10/24");
            assert_eq!(rows[4].key, "wired-ipv6");
            assert_eq!(rows[4].value, format!("fe80::17%{device}/64"));
            assert_eq!(rows[5].value, format!("fe80::1%{device}"));
            assert_eq!(rows[6].value, format!("192.0.2.53, fe80::53%{device}, 2001:db8::53"));
        }
        for device in [None, Some("invalid%wlan-fixture".into())] {
            wired.routes.as_mut().unwrap().device = device;
            let rows = ethernet_readouts(&wired);
            assert_eq!(rows[4].value, t!("Unknown"));
            assert_eq!(rows[5].value, t!("Unknown"));
            assert_eq!(rows[6].value, "192.0.2.53, 2001:db8::53");
        }
        wired.routes = None;
        assert!(ethernet_readouts(&wired)[1..].iter().all(|row| row.value == t!("Unknown")));
        });
    }

    #[test]
    fn w52_network_route_names_stay_distinct_across_cached_link_transitions() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;

        let dns = vec!["2001:db8::53".to_owned()];
        let mut wifi = fixture(&dns);
        let wireless = CachedIpv6 {
            device: Some("wlan-fixture"),
            address: Some(("2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        let mut wired = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                device: Some("usb-fixture".into()),
                ipv6: Some(("2001:db8:ffff:eeee:dddd:cccc:bbbb:aaaa".parse().unwrap(), 128)),
                gateway6: Some("2001:db8::1".parse().unwrap()),
                dns: dns.clone(),
                ..Default::default()
            }),
        };
        let wifi_label = format!("{} · IPv6", t!("Wi-Fi"));
        let wire_label = format!("{} · IPv6", t!("Ethernet"));
        let assert_route = |row: &Readout, key: &str, label: &str, value: &str| {
            assert_eq!((row.key, row.label.as_ref(), row.value.as_str()), (key, label, value));
        };
        assert_route(&project_ipv6(&wifi, wireless)[0], "ipv6", &wifi_label,
                     "2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff/64");
        let wired_rows = ethernet_readouts(&wired);
        assert_route(&wired_rows[4], "wired-ipv6", &wire_label,
                     "2001:db8:ffff:eeee:dddd:cccc:bbbb:aaaa/128");
        assert_eq!(wired_rows[5].value, "2001:db8::1");
        assert_eq!(wired_rows[6].value, "2001:db8::53");

        // Retired Wi-Fi lease and two ambiguous wired ports cannot retain
        // yesterday's route, even when the row and its focus ID stay present.
        wifi.link = Link::Disconnected;
        assert_route(&project_ipv6(&wifi, wireless)[0], "ipv6", &wifi_label, t!("Unknown"));
        wired.routes = None;
        assert_route(&ethernet_readouts(&wired)[4], "wired-ipv6", &wire_label, t!("Unknown"));

        wifi.link = Link::Connected;
        wifi.address_receipt_current = false;
        assert_route(&project_ipv6(&wifi, wireless)[0], "ipv6", &wifi_label, t!("Unknown"));
        wifi.address_receipt_current = true;
        let replacement = CachedIpv6 {
            device: Some("wlan-fixture"),
            address: Some(("2001:db8::2".parse().unwrap(), 64)),
            gateway: None,
        };
        assert_route(&project_ipv6(&wifi, replacement)[0], "ipv6", &wifi_label, "2001:db8::2/64");
        assert_route(&ethernet_readouts(&wired)[4], "wired-ipv6", &wire_label, t!("Unknown"));
        });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m29yr_details_distinguishes_proven_absent_default_by_family() {
        use crate::bigpicture::{focus::Scroller, system::SystemMonitor};
        use std::time::{Duration, Instant};
        let monitor = SystemMonitor::offline_test_monitor();
        for (case, expected) in [
            (0, [(None, true), (Some("a-one"), false)]), // real double-empty IPv4
            (1, [(None, false), (Some("a-one"), false)]), // malformed JSON
            (2, [(None, false), (Some("a-one"), false)]), // switches inside bracket
            (3, [(None, false), (Some("a-one"), false)]), // policy selector
            (4, [(None, false), (Some("a-one"), false)]), // nonempty but unselected table
            (5, [(Some("b-two"), false), (None, true)]), // prove absent IPv6 independently
            (6, [(Some("b-two"), false), (None, false)]), // policy changes inside IPv6 bracket
            (7, [(None, false), (Some("a-one"), false)]), // both command paths fail
        ] {
            monitor.execute_offline_default_fixture(case, u64::from(case) + 1);
            let status = monitor.offline_cached_at(Instant::now());
            assert_eq!(status.controls.default_route_details(), expected, "fixture {case}");
            assert_eq!(status.controls.default_route_interfaces(), expected.map(|(port, _)| port));
        }
        // A previously verified absence expires exactly like a port receipt.
        monitor.execute_offline_default_fixture(0, 9);
        monitor.age_offline_default_route_observation(Duration::from_secs(7));
        assert_eq!(monitor.offline_cached_at(Instant::now()).controls.default_route_details(), [(None, false); 2]);

        let dns = vec!["192.0.2.53".to_owned()];
        let wifi = fixture(&dns);
        let inet6 = CachedIpv6 { device: Some("a-one"),
            address: Some(("2001:db8::17".parse().unwrap(), 64)), gateway: Some("fe80::1".parse().unwrap()) };
        crate::builtin::with_language(i18n::Lang::English, || {
        assert_eq!(project_with_family(&wifi, inet6.device, Some(inet6))[2].value, "192.0.2.27/24");
        assert_eq!(project(&wifi)[4].value, "192.0.2.53");
        });
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(760.0, 600.0));
        let pane = Rect::from_min_size(pos2(160.0, 12.0), vec2(285.0, 390.0));
        for (lang, none, unknown) in [(i18n::Lang::SimplifiedChinese, "无", "未知"),
            (i18n::Lang::French, "Aucun", "Inconnu")]
        {
            crate::builtin::with_language(lang, || for scale in [1.0, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                settings_paint::publish_native_text_scale(&ctx, (scale * 100.0) as u8);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                for (case, generation, four, six) in [(0, 10, none, "a-one"), (1, 11, unknown, "a-one"), (5, 12, "b-two", none)] {
                    // Use a fresh offline monitor per pass; generation is
                    // monotonic within a monitor and cached readings are real.
                    let sample = SystemMonitor::offline_test_monitor();
                    sample.execute_offline_default_fixture(case, generation);
                    let status = sample.offline_cached_at(Instant::now());
                    let routes = status.controls.default_route_details();
                    for (key, family, value) in [("default-iface4", "IPv4", four), ("default-iface6", "IPv6", six)] {
                        let id = info_id(key);
                        let mut render = |offset: f32| {
                            let mut row = Rect::NOTHING;
                            let mut extent = 0.0;
                            focus.current = Some(id);
                            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                                ..Default::default() }, |ui| {
                                focus.begin(ui, None, false);
                                let origin = pane.top() - offset;
                                let body = draw_with_default_routes(ui, &mut focus, pane, pane.x_range(),
                                    origin, scale, true, Place::Page, &wifi, Some(inet6), None, None, None, Some(routes), false);
                                assert_eq!(body.action, None);
                                row = focus.focused().expect("real details row registered").0;
                                extent = body.next_y - origin;
                                assert_eq!(focus.current, Some(id));
                            });
                            textures.finish(&mut output);
                            (row, extent, output.shapes)
                        };
                        let (initial, extent, _) = render(0.0);
                        let mut scroll = Scroller::default();
                        scroll.reveal(initial.top() - pane.top(), initial.bottom() - pane.top(), pane.height(), 0.0);
                        scroll.clamp(extent, pane.height());
                        let (row, _, shapes) = render(scroll.target);
                        assert!(pane.expand(0.5).contains_rect(row), "{}% {family}", scale * 100.0);
                        let label = route_label(t!("Default route"), family);
                        for content in [label.as_str(), value] {
                            assert!(shapes.iter().any(|s| s.clip_rect.intersects(row)
                                && has_value(&s.shape, content)), "{family}: missing {content}");
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_m45x_ethernet_visit_retires_old_offline_reason_before_new_default() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;

        // A valid current negative receipt keeps its explicit negative label.
        let old_port = EthernetReadback {
            status: EthernetStatus::NoInternet,
            routes: Some(EthernetRoutes {
                device: Some("fixture-old".into()),
                ipv4: "192.0.2.27/24".into(),
                gateway4: "192.0.2.1".into(),
                dns: vec!["192.0.2.53".into()],
                reachability: EthernetReachability::NoInternet,
                ..Default::default()
            }),
        };
        let value = |rows: &[Readout], key: &str| {
            rows.iter().find(|row| row.key == key).unwrap().value.clone()
        };
        let rows = ethernet_readouts(&old_port);
        assert_eq!(value(&rows, "wired-status"), t!("Connected without Internet"));
        assert_eq!(value(&rows, "wired-internet"), t!("No Internet access"));

        // Same boundary as the production Settings host on a new visit:
        // keep the carrier/activation header but retire the older route group.
        let mut waiting = old_port.clone();
        waiting.routes = None;
        let new_default = [(None, true), (Some("fixture-new"), false)];
        let rows = ethernet_readouts(&waiting);
        let defaults = default_route_readouts(new_default);
        assert_eq!(defaults[0].value, t!("None"));
        assert_eq!(defaults[1].value, "fixture-new");
        assert_eq!(value(&rows, "wired-status"), t!("Connected"));
        for key in ["wired-internet", "wired-ipv4", "wired-gw4", "wired-ipv6",
            "wired-gw6", "wired-dns", "wired-rate"]
        {
            assert_eq!(value(&rows, key), t!("Unknown"), "{key}");
        }

        let new_port = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                device: Some("fixture-new".into()),
                ipv6: Some(("2001:db8:1::7".parse().unwrap(), 64)),
                gateway6: Some("fe80::1".parse().unwrap()),
                dns: vec!["fe80::53".into()],
                reachability: EthernetReachability::Full,
                ..Default::default()
            }),
        };
        let mut rows = ethernet_readouts(&new_port);
        for row in &mut rows {
            settle_readout_gateway(row, Some("fixture-new"), new_default);
        }
        assert_eq!(value(&rows, "wired-internet"), t!("Connected"));
        assert_eq!(value(&rows, "wired-ipv4"), t!("Unknown"));
        assert_eq!(value(&rows, "wired-ipv6"), "2001:db8:1::7/64");
        assert_eq!(value(&rows, "wired-gw6"), "fe80::1%fixture-new");
        assert_eq!(value(&rows, "wired-dns"), "fe80::53%fixture-new");

        for (status, expected) in [
            (EthernetStatus::Unknown, t!("Unknown")),
            (EthernetStatus::Connecting, t!("Connecting…")),
            (EthernetStatus::Disconnected, t!("Disconnected")),
        ] {
            let rows = ethernet_readouts(&EthernetReadback { status, routes: None });
            assert_eq!(rows.len(), 1, "an absent link has no route rows");
            assert_eq!(rows[0].value, expected);
        }
        });
    }

    #[test]
    fn w52_dualstack_default_handoff_paints_only_same_interface_gateways() {
        use crate::bigpicture::{focus::Scroller, system::net_diag::EthernetRoutes};
        // Hold the existing test locale lease across construction and paint:
        // concurrent localization fixtures otherwise change the expected and
        // produced Unknown/status/field labels between frames.
        crate::builtin::with_language(i18n::Lang::English, || {
        let wifi_dns = vec!["2001:db8:ffff:abcf:1234:5678:9abc:def0".to_owned()];
        let mut wifi = fixture(&wifi_dns);
        let wifi_device = "wlan-fixture123";
        let wireless = CachedIpv6 {
            device: Some(wifi_device),
            address: Some(("2001:db8:ffff:abcd:1234:5678:1234:5678".parse().unwrap(), 64)),
            gateway: Some("fe80::2".parse().unwrap()),
        };
        let mut wired = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                device: Some("eth-fixture".into()),
                ipv4: "198.51.100.2/24".into(),
                gateway4: "198.51.100.1".into(),
                ipv6: Some(("2001:db8:1::2".parse().unwrap(), 64)),
                gateway6: Some("fe80::1".parse().unwrap()),
                dns: vec!["198.51.100.53".into()],
                ..Default::default()
            }),
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 2800.0));
        // A real clipped viewport with independent 150% font/view scaling.
        // Do not assume all wrapped rows fit even a very tall synthetic pane.
        let pane = Rect::from_min_size(pos2(200.0, 12.0), vec2(320.0, 720.0));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        settings_paint::publish_native_text_scale(&ctx, 150);
        let mut focus = Focus::default();

        // No invented Internet result when only signal plus the physical link
        // has proof. Start with separate v4/v6 defaults on wired and Wi-Fi.
        let status = format!("{} · ExampleWiFi (74%) · {} · {}: {}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"));
        wifi.status_label = Some(&status);
        let mut reveals = 0;
        let mut frame = |wifi: &CachedNetwork<'_>, wired: &EthernetReadback, defaults,
                         key, expected: &str, owner: Option<&str>| {
            let id = info_id(key);
            let mut draw_frame = |offset: f32| {
                focus.current = Some(id);
                let origin = pane.top() - offset;
                let mut bounds = Rect::NOTHING;
                let mut extent = 0.0;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let result = draw_with_default_route_interfaces(
                        ui, &mut focus, pane, pane.x_range(), origin, 1.5, true, Place::Page,
                        wifi, Some(wireless), Some(wired), None, None, Some(defaults),
                    );
                    assert_eq!(result.action, None);
                    assert_eq!(focus.current, Some(id));
                    bounds = focus.focused().expect("actual focused readout").0;
                    extent = result.next_y - origin;
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (bounds, extent, output.shapes)
            };
            let (mut bounds, extent, mut shapes) = draw_frame(0.0);
            assert_eq!(bounds.x_range(), pane.x_range());
            assert!(bounds.height() <= pane.height(), "{key}: fixture row can fit the viewport");
            if !pane.contains_rect(bounds) {
                // Focus registers the measured full row even when its paint
                // is outside the clip. Reveal via the existing scroll model,
                // then require real visible text, not an offscreen layout.
                let mut scroll = Scroller::default();
                scroll.reveal(bounds.top() - pane.top(), bounds.bottom() - pane.top(), pane.height(), 0.0);
                scroll.clamp(extent, pane.height());
                assert!(scroll.target > 0.0, "{key}: reveal requires a positive offset");
                let (revealed, _, shown) = draw_frame(scroll.target);
                bounds = revealed;
                shapes = shown;
                reveals += 1;
            }
            assert!(pane.expand(0.5).contains_rect(bounds), "{key}: focused readout was not revealed");
            let clip = bounds.intersect(pane);
            let heading = match key {
                "gw" => route_label(t!("Wi-Fi"), "GW"),
                "gw6" => route_label(t!("Wi-Fi"), "IPv6 GW"),
                "dns" => route_label(t!("Wi-Fi"), "DNS"),
                "wired-gw4" => route_label(t!("Ethernet"), "GW"),
                "wired-gw6" => route_label(t!("Ethernet"), "IPv6 GW"),
                "wired-dns" => route_label(t!("Ethernet"), "DNS"),
                "wired-status" => t!("Ethernet").to_owned(),
                "status" => t!("Wi-Fi status").to_owned(),
                "default-iface4" => route_label(t!("Default route"), "IPv4"),
                _ => panic!("unexpected frozen readout key {key}"),
            };
            let heading = owner.map_or(heading.clone(), |device| format!("{heading} ({device})"));
            let painted = |exact: &str| {
                // line_galley positions the raw origin using galley.rect.min.
                // Match the row's actual clip and full translated bounds,
                // not a font-dependent untransformed origin or another row.
                let text = shapes.iter().find_map(|entry| match &entry.shape {
                    Shape::Text(text) if entry.clip_rect == clip && text.galley.job.text == exact => Some(text),
                    _ => None,
                }).unwrap_or_else(|| panic!("{key}: exact text not painted in its focused row: {exact}"));
                assert!(!text.galley.elided, "{key}: full text must remain unelided");
                let painted_bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(bounds.expand(0.5).contains_rect(painted_bounds), "{key}: text outside row");
                assert!(clip.expand(0.5).contains_rect(painted_bounds), "{key}: text outside visible clip");
                painted_bounds
            };
            let label = painted(&heading);
            let value = painted(expected);
            assert!(label.bottom() <= value.top() + 0.5, "{key}: owner label overlaps value");
        };
        let split = [Some("eth-fixture"), Some(wifi_device)];
        let vpn = [Some("vpn-fixture"), Some(wifi_device)];
        let moved = [Some(wifi_device), Some("vpn-fixture")];
        frame(&wifi, &wired, split, "wired-gw4", "198.51.100.1", Some("eth-fixture"));
        frame(&wifi, &wired, split, "gw", t!("Unknown"), Some(wifi_device));
        frame(&wifi, &wired, split, "wired-gw6", t!("Unknown"), Some("eth-fixture"));
        frame(&wifi, &wired, split, "gw6", "fe80::2%wlan-fixture123", Some(wifi_device));
        frame(&wifi, &wired, vpn, "wired-gw4", t!("Unknown"), Some("eth-fixture"));
        frame(&wifi, &wired, vpn, "wired-dns", "198.51.100.53", Some("eth-fixture"));
        frame(&wifi, &wired, vpn, "status", &status, None);
        frame(&wifi, &wired, vpn, "default-iface4", "vpn-fixture", None);
        frame(&wifi, &wired, moved, "gw", "192.0.2.1", Some(wifi_device));
        frame(&wifi, &wired, moved, "gw6", t!("Unknown"), Some(wifi_device));
        frame(&wifi, &wired, moved, "dns", &wifi_dns[0], Some(wifi_device));

        wired.status = EthernetStatus::Disconnected;
        frame(&wifi, &wired, moved, "wired-status", t!("Disconnected"), None);
        wifi.address_receipt_current = false;
        frame(&wifi, &wired, moved, "gw", t!("Unknown"), None);
        frame(&wifi, &wired, moved, "dns", t!("Unknown"), None);
        drop(frame);
        assert!(reveals > 0, "frozen case exercised real scroll reveal at large text scale");
        });
    }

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
    fn w44_network_back_reveals_before_acting_at_large_text_scale() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns = Vec::new();
        let cached = fixture(&dns);
        check_cached_back_reveal(back_id(), |ui, focus, clip, y, s, active| {
            draw(ui, focus, clip, clip.x_range(), y, s, active, Place::Page, &cached).action
                == Some(DetailsAction::Back)
        });
        });
    }

    #[test]
    fn w53_details_verified_absent_gateways_and_wired_dns_render_by_family() {
        use crate::bigpicture::system::net_diag::{EthernetRoutes, EthernetWitness, ethernet_samples, project_ethernet};
        const PORT: &str = concat!(
            "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
            "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/5\n",
            "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/8\n",
            "IP4.ADDRESS[1]:198.51.100.2/24\nIP4.GATEWAY:198.51.100.1\n",
            "IP6.ADDRESS[1]:2001:db8:1::2/64\nIP6.GATEWAY:fe80::2\n",
        );
        let proof = EthernetWitness { carrier: true, ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
            ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()), default4: true, default6: true,
            connectivity: [4, 4] };
        let project_wire = |raw: &str| project_ethernet(ethernet_samples(raw).unwrap(), vec![proof.clone()]).unwrap();
        let empty = project_wire(PORT);
        let invalid = project_wire(&format!("{PORT}IP4.DNS[1]:broken\nIP4.DNS[2]:198.51.100.53\n"));
        let mixed = project_wire(&format!("{PORT}IP4.DNS[1]:broken\nIP4.DNS[2]:198.51.100.53\nIP6.DNS[1]:2001:db8:1::53\n"));
        let ambiguous = EthernetReadback { status: EthernetStatus::Connected, routes: None };
        let disconnected = EthernetReadback { status: EthernetStatus::Disconnected, routes: Some(EthernetRoutes::default()) };
        let wifi_dns = vec!["192.0.2.53".to_owned()];
        let wifi = fixture(&wifi_dns);
        let v6 = CachedIpv6 { device: Some("wlan-fixture"),
            address: Some(("2001:db8::17".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()) };

        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(language, || for pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 3000.0));
                let pane = Rect::from_min_size(pos2(100.0, 15.0), vec2(1000.0, 2800.0));
                let mut focus = Focus::default();
                let unknown = t!("Unknown");
                let not_reported = t!("Not reported");
                let render = |focus: &mut Focus, textures: &mut crate::test_textures::FrameTextures,
                              defaults: DefaultRouteDetails<&str>, wire: &EthernetReadback,
                              key: &'static str, value: &str| {
                    let id = info_id(key);
                    focus.current = Some(id);
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin(ui, None, false);
                        draw_with_default_routes(ui, focus, pane, pane.x_range(), pane.top(), 1.0,
                            true, Place::Page, &wifi, Some(v6), Some(wire), None, None, Some(defaults), false);
                    });
                    textures.finish(&mut output);
                    let row = focus.focused().expect("real readout row").0;
                    assert_eq!(focus.current, Some(id));
                    assert!(pane.contains_rect(row), "{key} at {pct}%");
                    fn value_in_row(shape: &Shape, area: Rect, expected: &str) -> bool {
                        match shape {
                            Shape::Text(t) => area.intersects(t.galley.rect.translate(t.pos.to_vec2()))
                                && t.galley.job.text == expected && !t.galley.elided,
                            Shape::Vec(children) => children.iter().any(|child| value_in_row(child, area, expected)),
                            _ => false,
                        }
                    }
                    assert!(output.shapes.iter().any(|shape| shape.clip_rect.intersects(row)
                        && value_in_row(&shape.shape, row, value)), "{key}: {value}");
                };
                for (defaults, selected) in [
                    ([(Some("wlan-fixture"), false), (Some("wlan-fixture"), false)],
                        ["192.0.2.1", "fe80::1%wlan-fixture", unknown, unknown]),
                    ([(Some("eth-fixture"), false), (Some("eth-fixture"), false)],
                        [unknown, unknown, "198.51.100.1", "fe80::2%eth-fixture"]),
                    ([(None, true), (None, false)], [unknown, "fe80::1%wlan-fixture", unknown, "fe80::2%eth-fixture"]),
                    ([(None, false), (None, true)], ["192.0.2.1", unknown, "198.51.100.1", unknown]),
                    ([(None, false), (None, false)],
                        ["192.0.2.1", "fe80::1%wlan-fixture", "198.51.100.1", "fe80::2%eth-fixture"]),
                ] {
                    for (key, value) in ["gw", "gw6", "wired-gw4", "wired-gw6"].into_iter().zip(selected) {
                        render(&mut focus, &mut textures, defaults, &empty, key, value);
                    }
                    render(&mut focus, &mut textures, defaults, &empty, "wired-dns", not_reported);
                    render(&mut focus, &mut textures, defaults, &empty, "dns", "192.0.2.53");
                }
                for (wire, label) in [(&invalid, unknown), (&mixed, "2001:db8:1::53"), (&ambiguous, unknown)] {
                    render(&mut focus, &mut textures, [(None, false); 2], wire, "wired-dns", label);
                }
                assert_eq!(ethernet_readouts(&disconnected).len(), 1);
                render(&mut focus, &mut textures, [(None, false); 2], &disconnected, "wired-status", t!("Disconnected"));
            });
        }
    }

    #[test]
    fn w52_m24c_network_dualstack_async_interface_reflow_reveals_current_focus() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        let short_dns = vec!["192.0.2.53".to_owned()];
        let long_dns: Vec<_> = (1..=8).map(|i| format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{i:x}")).collect();
        let old_wifi = fixture(&short_dns);
        let mut new_wifi = fixture(&long_dns);
        new_wifi.addresses = Some(CachedAddresses { ipv4: "", gateway: "", dns: &long_dns });
        let old_v6 = CachedIpv6 {
            device: Some("wlan-old"), address: Some(("2001:db8::10".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        let new_v6 = CachedIpv6 {
            device: Some("wlan-new"), address: Some(("2001:db8::11".parse().unwrap(), 64)),
            gateway: Some("fe80::2".parse().unwrap()),
        };
        let wired = |device: &str, ipv4: &str, gateway4: &str| EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                device: Some(device.into()), ipv4: ipv4.into(), gateway4: gateway4.into(),
                ipv6: Some(("2001:db8:1::11".parse().unwrap(), 64)),
                gateway6: Some("fe80::3".parse().unwrap()), dns: vec!["2001:db8::53".into()],
                ..Default::default()
            }),
        };
        let old_wire = wired("eth-old", "198.51.100.4/24", "198.51.100.1");
        let new_wire = wired("eth-new", "", "");
        let old_defaults = [Some("eth-old"), Some("wlan-old")];
        let new_defaults = [None, Some("wlan-new")]; // independent IPv4 outage
        let [_, _, ip4, gw4, _, _] = project_with_family(&new_wifi, new_v6.device, Some(new_v6));
        assert_eq!(ip4.value, t!("Unknown"));
        assert_eq!(gw4.value, t!("Unknown"));
        let mut wifi_gateway6 = project_ipv6(&new_wifi, new_v6)[1].clone();
        settle_readout_gateway(&mut wifi_gateway6, new_v6.device, new_defaults.map(|interface| (interface, false)));
        assert_eq!(wifi_gateway6.value, "fe80::2%wlan-new");
        assert_eq!(ethernet_readouts(&new_wire)[2].value, t!("Unknown"));
        assert_eq!(ethernet_readouts(&new_wire)[4].value, "2001:db8:1::11/64");

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        settings_paint::publish_native_text_scale(&ctx, 150);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 2800.0));
        let large = Rect::from_min_size(pos2(200.0, 20.0), vec2(220.0, 2200.0));
        let target = info_id("clock");
        let mut focus = Focus::default();
        focus.current = Some(target);
        let mut frame = |pane: Rect, origin: f32, wifi: &CachedNetwork<'_>, v6: CachedIpv6<'_>,
                         wire: &EthernetReadback, defaults: [Option<&str>; 2]| {
            let mut rect = Rect::NOTHING;
            let mut extent = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let result = draw_with_default_route_interfaces(
                    ui, &mut focus, pane, pane.x_range(), origin, 1.5, true, Place::Page,
                    wifi, Some(v6), Some(wire), None, None, Some(defaults),
                );
                assert_eq!(result.action, None);
                assert_eq!(focus.current, Some(target));
                rect = focus.focused().expect("real focused clock row").0;
                extent = result.next_y - origin;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (rect, extent, focus.moved)
        };
        let (row, _, _) = frame(large, large.top(), &old_wifi, old_v6, &old_wire, old_defaults);
        let pane = Rect::from_min_size(large.min, vec2(large.width(), row.height() + 12.0));
        let old_offset = row.top() - large.top() - 4.0;
        let origin = pane.top() - old_offset;
        let (settled, _, _) = frame(pane, origin, &old_wifi, old_v6, &old_wire, old_defaults);
        assert!(pane.contains_rect(settled));
        let (changed, extent, moved) = frame(pane, origin, &new_wifi, new_v6, &new_wire, new_defaults);
        assert!(!reached_row(changed, pane), "async wrapped leases moved the same row");
        assert!(moved, "reflow should reveal without another controller press");
        let mut scroll = crate::bigpicture::focus::Scroller::default();
        scroll.pos = old_offset;
        scroll.target = old_offset;
        scroll.reveal(changed.top() - origin, changed.bottom() - origin, pane.height(), 0.0);
        scroll.clamp(extent, pane.height());
        let (revealed, _, moved_again) = frame(pane, pane.top() - scroll.target,
            &new_wifi, new_v6, &new_wire, new_defaults);
        assert!(reached_row(revealed, pane));
        assert!(!moved_again, "ordinary settled scroll does not re-arm the reveal");

        // A user can already be partway through a long readout. Position a
        // sliver of the selected row on the edge the lease reflow will cross.
        // This is still the same read-only focus ID, not a Back activation.
        let shift = changed.top() - settled.top();
        assert!(shift.abs() > 2.0);
        let sliver_top = if shift > 0.0 { pane.bottom() - 1.0 }
            else { pane.top() - settled.height() + 1.0 };
        let partial_origin = origin + sliver_top - settled.top();
        let (partial, _, _) = frame(pane, partial_origin, &old_wifi, old_v6, &old_wire, old_defaults);
        assert!(partial.intersect(pane).is_positive() && !reached_row(partial, pane));
        let (out, _, moved) = frame(pane, partial_origin, &new_wifi, new_v6, &new_wire, new_defaults);
        assert!(!out.intersect(pane).is_positive());
        assert!(moved, "losing the last visible portion on reflow must reveal the same row");
        });
    }

    #[test]
    fn w44_readout_reflow_preserves_stable_identity_without_fighting_scroll() {
        let row = info_id("clock");
        let clip = Rect::from_min_max(pos2(240.0, 80.0), pos2(500.0, 220.0));
        let old = ReadoutGeometry {
            id: row, frame: 17, content_top: 400.0, height: 90.0, view: clip.size(), reached: true, visible: true,
        };
        let unchanged = ReadoutGeometry { frame: 18, reached: false, ..old };
        assert!(!old.needs_reveal(unchanged, false), "ordinary scrolling is not reflow");
        assert!(old.needs_reveal(ReadoutGeometry { content_top: 490.0, ..unchanged }, false));
        assert!(!old.needs_reveal(ReadoutGeometry { id: info_id("dns"), content_top: 490.0, ..unchanged }, false));
        assert!(!old.needs_reveal(ReadoutGeometry { frame: 20, content_top: 490.0, ..unchanged }, false));
        assert!(!old.needs_reveal(ReadoutGeometry { reached: true, content_top: 401.0, ..unchanged }, false));
        let off_after_reflow = ReadoutGeometry {
            visible: false, content_top: 490.0, ..unchanged
        };
        let partly_visible = ReadoutGeometry { reached: false, ..old };
        assert!(partly_visible.needs_reveal(off_after_reflow, true));
        assert!(!partly_visible.needs_reveal(off_after_reflow, false));
        assert!(!partly_visible.needs_reveal(ReadoutGeometry { visible: true, ..off_after_reflow }, true));
        assert!(!partly_visible.needs_reveal(ReadoutGeometry { content_top: 400.0, ..off_after_reflow }, true));
        assert!(!(ReadoutGeometry { visible: false, ..partly_visible }).needs_reveal(off_after_reflow, true));
        assert!(reached_row(Rect::from_min_max(pos2(240.0, 85.0), pos2(500.0, 180.0)), clip));
        assert!(!reached_row(Rect::from_min_max(pos2(240.0, 138.0), pos2(500.0, 230.0)), clip));
        assert!(reached_row(Rect::from_min_max(pos2(240.0, 75.0), pos2(500.0, 335.0)), clip));
    }

    #[test]
    fn w52_network_readout_keeps_high_contrast_focus_on_the_wrapped_row() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 780.0));
        let pane = Rect::from_min_size(pos2(240.0, 12.0), vec2(156.0, 740.0));
        let dns = Vec::new();
        let mut cached = fixture(&dns);
        let label = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        cached.observed_ssid = Some(label);
        cached.cache_active_ssid = Some(label);
        let target = info_id("ssid");
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            for high_contrast in [false, true] {
                let ctx = egui::Context::default();
                settings_paint::publish_native_text_scale(&ctx, 150);
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast);
                });
                let mut focus = Focus::default();
                focus.current = Some(target);
                let mut frame = |offset: f32, press: bool| {
                    let origin = pane.top() - offset;
                    let mut row = Rect::NOTHING;
                    let mut extent = 0.0;
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            focus.begin(ui, None, press);
                            let result = draw(ui, &mut focus, pane, pane.x_range(), origin, scale,
                                              true, Place::Page, &cached);
                            assert_eq!(result.action, None);
                            assert_eq!(focus.current, Some(target));
                            row = focus.focused().expect("registered readout").0;
                            extent = result.next_y - origin;
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    (row, extent, focus.moved, output)
                };
                // Follow the network-details owner: reveal the registered
                // bounds after layout, then inspect the settled frame.
                let (initial, extent, moved, _) = frame(0.0, true);
                let mut scroll = crate::bigpicture::focus::Scroller::default();
                if !pane.contains_rect(initial) {
                    assert!(moved, "confirm must reveal the clipped readout");
                }
                if moved {
                    scroll.reveal(initial.top() - pane.top(), initial.bottom() - pane.top(),
                                  pane.height(), 16.0 * scale);
                }
                scroll.clamp(extent, pane.height());
                let (focused_rect, _, moved_again, output) = frame(scroll.target, false);
                assert!(!moved_again, "ordinary scrolling must not re-arm reveal");
                assert!(pane.contains_rect(focused_rect));
                assert!((focused_rect.height() - initial.height()).abs() < 0.01);
                assert_eq!(focused_rect.x_range(), pane.x_range());
                assert!(output.shapes.iter().any(|entry| matches!(&entry.shape, Shape::Text(text)
                    if text.galley.job.text == label && text.galley.rows.len() > 1)));
                assert_eq!(output.shapes.iter().filter(|entry| matches!(&entry.shape, Shape::Rect(r)
                    if r.rect == focused_rect && r.stroke.color == SpPalette::FOCUS_BG
                        && r.stroke.width >= 1.5 && r.stroke_kind == egui::StrokeKind::Inside)).count(),
                    usize::from(high_contrast));
            }
        }
        });
    }

    #[test]
    fn w52_passive_network_details_cannot_erase_active_reflow_observation() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let initial = Rect::from_min_size(pos2(240.0, 20.0), vec2(460.0, 660.0));
        let resized = Rect::from_min_size(initial.min, vec2(180.0, 100.0));
        let dns = Vec::new();
        let cached = fixture(&dns);
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let target = info_id("clock");
        focus.current = Some(target);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            for active in [true, false] {
                let result = draw(ui, &mut focus, initial, initial.x_range(), initial.top(), 1.0,
                                  active, Place::Page, &cached);
                assert_eq!(result.action, None);
                assert_eq!(focus.current, Some(target));
                assert!(initial.contains_rect(focus.focused().unwrap().0));
            }
        }));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let result = draw(ui, &mut focus, resized, resized.x_range(), resized.top(), 1.0,
                              true, Place::Page, &cached);
            assert_eq!(result.action, None);
            assert_eq!(focus.current, Some(target));
            assert!(!resized.intersects(focus.focused().unwrap().0));
            assert!(focus.moved, "viewport reflow must reveal the same focused readout");
        }));
        });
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
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let text = "网络连接与缓存状态 Network connection and cached status";
            for s in [1.0_f32, 1.5] {
                let measure = |width| {
                    ReadoutLayout::new(ui.painter(), Rangef::new(0.0, width), s, text, "")
                        .label.size().y
                };
                assert!(measure(92.0 * s) > measure(1500.0 * s));
            }
        }));
    }

    #[test]
    fn m5_network_details_keeps_genuine_snapshot_values_and_hides_unmatched_routes() {
        crate::builtin::with_language(i18n::Lang::English, || {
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
        assert!(fields[1..5].iter().all(|f| f.value == t!("Unknown")));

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
        });
    }

    #[test]
    fn w40_anonymous_scoped_route_does_not_inherit_hotspot_label_or_signal() {
        crate::builtin::with_language(i18n::Lang::English, || {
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
        });
    }


    #[test]
    fn m25f_confirm_reads_a_tall_dns_tail_without_leaving_the_cached_row() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(530.0, 390.0));
        let pane = Rect::from_min_size(pos2(240.0, 70.0), vec2(154.0, 102.0));
        let dns = (1..=8)
            .map(|i| format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{i:x}"))
            .collect::<Vec<_>>();
        let cached = fixture(&dns);
        let value = dns.join(", ");
        let id = info_id("dns");
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            settings_paint::publish_native_text_scale(&ctx, 150);
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut frame = |offset, pressed| {
                let mut bounds = Rect::NOTHING;
                let mut scroll = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, pressed);
                    let result = draw(ui, &mut focus, pane, pane.x_range(),
                        pane.top() - offset, scale, true, Place::Page, &cached);
                    assert_eq!(result.action, None);
                    assert_eq!(focus.current, Some(id));
                    bounds = focus.focused().unwrap().0;
                    scroll = result.readout_scroll;
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (bounds, scroll, output.shapes)
            };

            let (row, hidden_scroll, _) = frame(0.0, true);
            assert!(row.height() > pane.height() * 2.0);
            assert_eq!(hidden_scroll, None, "first confirm only reveals an offscreen row");
            let mut offset = row.top() - pane.top();
            for page in 0..128 {
                let (row, next, shapes) = frame(offset, true);
                if let Some(next) = next {
                    assert!(next > offset && next - offset < pane.height(),
                        "successive pages overlap: {offset} -> {next}");
                    offset = next;
                } else {
                    assert!(page > 0 && row.bottom() <= pane.bottom() + 0.5);
                    assert!(shapes.iter().any(|shape| match &shape.shape {
                        Shape::Text(text) if text.galley.job.text == value => {
                            let bottom = text.pos.y + text.galley.rect.bottom();
                            !text.galley.elided && bottom > pane.top()
                                && bottom <= shape.clip_rect.bottom() + 0.5
                        }
                        _ => false,
                    }), "the same focused row paints the final resolver");
                    break;
                }
                assert!(page < 127, "readout paging failed to settle at the tail");
            }
        }
        });
    }

    #[test]
    fn w34_long_dns_uses_native_t_and_paints_to_the_end_of_its_focused_row() {
        crate::builtin::with_language(i18n::Lang::English, || {
        // The Wi-Fi readout parses the addresses and displays canonical IPv6,
        // not the original spelling. Non-sorted input also detects reordering.
        let dns: Vec<_> = [8_u16, 1, 6, 2, 5, 3, 7, 4]
            .into_iter()
            .map(|i| format!("2001:0DB8:FFFF:ABCF:1234:5678:9ABC:{i:04X}"))
            .collect();
        let value = [
            "2001:db8:ffff:abcf:1234:5678:9abc:8",
            "2001:db8:ffff:abcf:1234:5678:9abc:1",
            "2001:db8:ffff:abcf:1234:5678:9abc:6",
            "2001:db8:ffff:abcf:1234:5678:9abc:2",
            "2001:db8:ffff:abcf:1234:5678:9abc:5",
            "2001:db8:ffff:abcf:1234:5678:9abc:3",
            "2001:db8:ffff:abcf:1234:5678:9abc:7",
            "2001:db8:ffff:abcf:1234:5678:9abc:4",
        ].join(", ");
        let cached = fixture(&dns);
        let [_, _, _, _, readout, _] = project(&cached);
        assert_eq!(readout.key, "dns");
        assert_eq!(readout.value, value, "full canonical DNS list in receipt order");
        check_long_cached_readout(info_id("dns"), &route_label(t!("Wi-Fi"), "DNS"), &value, 3, |ui, focus, pane, span, origin, s| {
            let body = draw(ui, focus, pane, span, origin, s, true, Place::Page, &cached);
            assert_eq!(body.action, None);
            body.next_y
        });
        });
    }

    #[test]
    fn w52_wifi_hot_refresh_keeps_scaled_ssid_focus_without_old_signal_or_routes() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let ssid = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        let status = |signal: u8, reach: &str| format!(
            "{} · {ssid} ({signal}%) · {} · {}: {reach}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"),
        );
        let old_status = status(84, t!("Connected"));
        let new_status = status(12, t!("No Internet access"));
        let pending_status = format!("{} · {} · {}: {}",
            t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"));
        let dns = vec!["192.0.2.53".to_owned()];
        let replacement_dns = vec!["198.51.100.53".to_owned()];
        let mut old = fixture(&dns);
        old.observed_ssid = Some(ssid);
        old.cache_active_ssid = Some(ssid);
        old.status_label = Some(&old_status);
        let mut withdrawn = fixture(&dns);
        // Model a previously rendered observation retained by the caller:
        // the retired receipt cannot authorize this same name, signal or IP.
        withdrawn.cache_active_ssid = Some(ssid);
        withdrawn.observed_ssid = None;
        withdrawn.address_receipt_current = false;
        withdrawn.status_label = Some(&old_status);
        let mut replacement = fixture(&replacement_dns);
        replacement.observed_ssid = Some(ssid);
        replacement.cache_active_ssid = Some(ssid);
        replacement.status_label = Some(&new_status);
        replacement.addresses = Some(CachedAddresses {
            ipv4: "198.51.100.27/24", gateway: "198.51.100.1", dns: &replacement_dns,
        });

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(920.0, 900.0));
        let pane = Rect::from_min_size(pos2(220.0, 16.0), vec2(160.0, 840.0));
        let target = info_id("ssid");
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            settings_paint::publish_native_text_scale(&ctx, 150);
            let mut focus = Focus::default();
            focus.current = Some(target);
            for (snapshot, expected_status, expected_name, expected_routes) in [
                (&old, old_status.as_str(), ssid, ["192.0.2.27/24", "192.0.2.1", "192.0.2.53"]),
                (&withdrawn, pending_status.as_str(), t!("Unknown"), [t!("Unknown"); 3]),
                (&replacement, new_status.as_str(), ssid, [
                    "198.51.100.27/24", "198.51.100.1", "198.51.100.53",
                ]),
            ] {
                let fields = project(snapshot);
                assert_eq!(fields[0].value, expected_status);
                assert_eq!(fields[1].value, expected_name);
                for (field, expected) in fields[2..5].iter().zip(expected_routes) {
                    assert_eq!(field.value, expected, "route field {}", field.key);
                }

                let mut frame = |offset: f32, pressed| {
                    let origin = pane.top() - offset;
                    let mut focused = Rect::NOTHING;
                    let mut extent = 0.0;
                    let mut requested_reveal = false;
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            focus.begin(ui, None, pressed);
                            let result = draw(ui, &mut focus, pane, pane.x_range(),
                                origin, scale, true, Place::Page, snapshot);
                            assert_eq!(result.action, None);
                            assert_eq!(result.readout_scroll, None, "the SSID alone fits in the pane");
                            assert_eq!(focus.current, Some(target));
                            let (row, place) = focus.focused().expect("actual readout row");
                            assert_eq!(place, Place::Page);
                            focused = row;
                            extent = result.next_y - origin;
                            requested_reveal = focus.moved;
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    (focused, extent, requested_reveal, output.shapes)
                };

                // Keep testing the actual status paint at the top. At large V/T, the
                // wrapped status plus SSID need not fit at that same scroll offset.
                let (row, extent, reveal, top_shapes) = frame(0.0, true);
                assert!(top_shapes.iter().any(|entry| has_value(&entry.shape, expected_status)));
                let assert_no_retired_paint = |shapes: &[egui::epaint::ClippedShape]| {
                    let old_values = [
                        old_status.as_str(), "192.0.2.27/24", "192.0.2.1", "192.0.2.53",
                    ];
                    let paints = |value| shapes.iter().any(|entry| matches!(&entry.shape,
                        Shape::Text(text) if text.galley.job.text == value));
                    if expected_status != old_status.as_str() {
                        for value in old_values {
                            assert!(!paints(value), "must not paint retired readout {value}");
                        }
                    }
                    if !snapshot.address_receipt_current {
                        assert!(!paints(ssid), "must not paint the retired receipt's SSID");
                    }
                };
                assert_no_retired_paint(&top_shapes);

                let (row, shown_shapes) = if pane.contains_rect(row) {
                    (row, top_shapes)
                } else {
                    assert!(reveal, "confirm requests a reveal of the same SSID");
                    let mut scroll = crate::bigpicture::focus::Scroller::default();
                    scroll.reveal(row.top() - pane.top(), row.bottom() - pane.top(),
                        pane.height(), 16.0 * scale);
                    scroll.clamp(extent, pane.height());
                    assert!(scroll.target > 0.0);
                    let (shown, _, _, shapes) = frame(scroll.target, false);
                    (shown, shapes)
                };
                assert!(pane.contains_rect(row), "the same SSID is fully revealed at V={scale}");
                assert!(shown_shapes.iter().any(|entry| entry.clip_rect == row
                    && has_value(&entry.shape, expected_name)));
                assert_no_retired_paint(&shown_shapes);
            }
        }
        });
    }

    #[test]
    fn w37_full_length_unbroken_ssid_keeps_real_focus_and_scrollable_tail() {
        crate::builtin::with_language(i18n::Lang::English, || {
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
        });
    }

    #[test]
    fn w41_ipv6_is_independent_of_ipv4_but_never_outlives_the_group() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns = Vec::new();
        let mut input = fixture(&dns);
        input.addresses = Some(CachedAddresses { ipv4: "", gateway: "", dns: &dns });
        let ip = CachedIpv6 {
            device: Some("wlan-fixture"),
            address: Some(("2001:db8:ffff:abcf:1234:5678:9abc:def0".parse().unwrap(), 128)),
            gateway: Some("fe80::1".parse().unwrap()),
        };
        assert_eq!(project(&input)[2].value, t!("Unknown"));
        assert_eq!(project_ipv6(&input, ip)[0].value, "2001:db8:ffff:abcf:1234:5678:9abc:def0/128");
        assert_eq!(project_ipv6(&input, ip)[1].value, "fe80::1%wlan-fixture");

        input.cache_active_ssid = Some("Other AP");
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
        input.cache_active_ssid = input.observed_ssid;
        input.address_receipt_current = false;
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
        input.address_receipt_current = true;
        input.cache_unsettled = true;
        assert!(project_ipv6(&input, ip).iter().all(|entry| entry.value == t!("Unknown")));
        });
    }

    #[test]
    fn w41_full_ipv6_cidr_wraps_with_read_only_focus_and_a_scrollable_tail() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let value = "2001:db8:ffff:abcf:1234:5678:9abc:def0/128";
        let dns = Vec::new();
        let input = fixture(&dns);
        let ip = CachedIpv6 {
            device: Some("wlan-fixture"),
            address: Some(("2001:db8:ffff:abcf:1234:5678:9abc:def0".parse().unwrap(), 128)),
            gateway: None,
        };
        let label = format!("{} (wlan-fixture)", route_label(t!("Wi-Fi"), "IPv6"));
        check_long_cached_readout(info_id("ipv6"), &label, value, 2, |ui, focus, pane, span, origin, s| {
            let body = draw_with_ipv6(ui, focus, pane, span, origin, s, true, Place::Page, &input, Some(ip), None, None);
            assert_eq!(body.action, None);
            body.next_y
        });
        });
    }

    #[test]
    fn w52_scoped_ipv6_and_dns_list_paint_complete_readable_tail_at_large_text_scale() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let dns = vec!["fe80:abcd:ef01:2345:6789:abcd:ef01:2345".to_owned(),
            "2001:db8:ffff:abcf:1234:5678:9abc:def0".to_owned()];
        let device = "wlan-fixture123";
        let value = format!("{}%{device}, {}", dns[0], dns[1]);
        let input = fixture(&dns);
        let ip = CachedIpv6 { address: None, gateway: None, device: Some(device) };
        let label = format!("{} ({device})", route_label(t!("Wi-Fi"), "DNS"));
        check_long_cached_readout(info_id("dns"), &label, &value, 3,
            |ui, focus, pane, span, origin, s| {
                let body = draw_with_ipv6(ui, focus, pane, span, origin, s, true, Place::Page, &input, Some(ip), None, None);
                assert_eq!(body.action, None);
                body.next_y
            });
        });
    }


    #[test]
    fn m42b_same_ssid_timeout_then_ipv6_only_keeps_readout_and_back_coherent() {
        use crate::bigpicture::system::net_diag::{
            self, ScopedWifiReadback, WifiLinkRates, WifiReachability,
            default_network_details::{self, Wifi},
        };
        use std::time::Duration;

        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            settings_paint::publish_native_text_scale(&ctx, 150);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut nav = Navigation::default();
            assert!(nav.enter(true, Some(3), 24.0, 38.0));
            let opened = nav.opened_at().unwrap();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 2400.0));
            let pane = Rect::from_min_size(pos2(160.0, 12.0), vec2(320.0, 2340.0));

            let mut prior = net_diag::bracketed_wifi_dns_fixture("", "", 4).unwrap();
            prior.network.detail.dns = vec!["192.0.2.53".into(), "2001:db8::53".into()];
            prior.network.detail.directional_link_rates = Some(WifiLinkRates {
                tx_kbps: Some(866_700), rx_kbps: Some(600_000),
            });
            let mut next = prior.clone();
            next.ap.as_mut().unwrap().signal = Some(33);
            next.network.detail.ip4_address.clear();
            next.network.detail.gateway.clear();
            next.network.detail.dns = vec![
                "2001:db8:ffff:abcf:1234:5678:9abc:def0".into(),
                "fe80:abcd:ef01:2345:6789:abcd:ef01:2345".into(),
            ];
            let device = next.network.detail.device.clone();
            next.ipv6.address = Some(("2001:db8:abcd:ffff:eeee:dddd:cccc:10".parse().unwrap(), 64));
            next.ipv6.gateway = Some("fe80::2".parse().unwrap());
            next.network.detail.directional_link_rates = Some(WifiLinkRates {
                tx_kbps: None, rx_kbps: Some(120_500),
            });
            next.link_rate_kbps = None;
            next.reachability = WifiReachability::Full;
            let prior = (prior, opened + Duration::from_millis(1));
            let next = (next, opened + Duration::from_millis(3));
            let long_dns = format!(
                "2001:db8:ffff:abcf:1234:5678:9abc:def0, fe80:abcd:ef01:2345:6789:abcd:ef01:2345%{device}"
            );

            let mut frame = |receipt: Option<&(ScopedWifiReadback, std::time::Instant)>, press| {
                let observed = ScopedWifiReadback::for_visit(receipt, opened);
                let (root, group) = default_network_details::project_bound(Wifi::Connected, false, observed);
                let dns: Vec<String> = root.dns.iter().map(|value| (*value).to_owned()).collect();
                let cache = CachedNetwork {
                    link: Link::Connected, status_label: None,
                    observed_ssid: root.ssid, cache_active_ssid: root.ssid,
                    cache_unsettled: false, address_receipt_current: group.is_some(),
                    addresses: group.map(|_| CachedAddresses {
                        ipv4: root.ipv4.unwrap_or_default(), gateway: root.gateway.unwrap_or_default(), dns: &dns,
                    }),
                    clock_status: None,
                };
                let ip = group.map(|group| CachedIpv6 {
                    address: group.ipv6.address, gateway: group.ipv6.gateway,
                    device: Some(group.network.detail.device.as_str()),
                }).unwrap_or_default();
                let mut action = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.current = Some(back_id());
                    focus.begin(ui, None, press);
                    action = draw_with_default_routes_and_scroll(
                        ui, &mut focus, pane, pane.x_range(), pane.top(), 1.5, true, Place::Page,
                        &cache, Some(ip), None, group.and_then(|g| g.link_rate_kbps),
                        group.and_then(|g| g.network.detail.directional_link_rates),
                        None, root.no_dns_reported, false,
                    ).action;
                });
                textures.finish(&mut output);
                (root.detail_value(), output.shapes, action)
            };

            let old = ["192.0.2.27/24", "192.0.2.1", "192.0.2.53, 2001:db8::53",
                "Transmit: 866.7 Mbit/s · Receive: 600 Mbit/s"];
            let (root, shown, action) = frame(Some(&prior), false);
            assert_eq!(action, None);
            assert!(root.contains(old[0]) && root.contains(old[1]) && root.contains(old[2]));
            for value in old {
                assert!(shown.iter().any(|s| s.clip_rect.is_positive() && has_value(&s.shape, value)), "missing {value}");
            }

            // A failed current probe publishes no group; an equal-floor
            // observation cannot bring its contents back either.
            let stale = (prior.0.clone(), opened);
            for receipt in [None, Some(&stale)] {
                let (missing, hidden, action) = frame(receipt, false);
                assert_eq!(action, None);
                assert!(!missing.contains("synthetic-same-ssid") && !missing.contains("192.0.2."));
                for value in old.into_iter().chain(["synthetic-same-ssid"]) {
                    assert!(!hidden.iter().any(|s| has_value(&s.shape, value)), "stale {value}");
                }
            }

            let (root, shown, action) = frame(Some(&next), false);
            assert_eq!(action, None);
            assert!(!root.contains("192.0.2.") && root.contains("IPv6 GW fe80::2%"));
            assert!(root.contains(&long_dns));
            let expected = ["synthetic-same-ssid", "2001:db8:abcd:ffff:eeee:dddd:cccc:10/64",
                &long_dns, "Receive: 120.5 Mbit/s"];
            for value in expected {
                assert!(shown.iter().any(|s| s.clip_rect.is_positive() && has_value(&s.shape, value)), "missing {value}");
            }
            let (dns_shape, dns_clip) = shown.iter().find_map(|item| match &item.shape {
                Shape::Text(run) if run.galley.job.text == long_dns => Some((run, item.clip_rect)),
                _ => None,
            }).expect("fresh DNS was painted");
            assert!(dns_shape.galley.rows.len() > 1);
            assert!(dns_clip.contains_rect(dns_shape.galley.rect.translate(dns_shape.pos.to_vec2())));
            for value in old {
                assert!(!shown.iter().any(|s| has_value(&s.shape, value)), "mixed old {value}");
            }

            // A fresh isolated controller confirmation, not the publication,
            // closes the leaf and returns the original parent row and pose.
            assert_eq!(frame(Some(&next), true).2, Some(DetailsAction::Back));
            assert_eq!(nav.back(), Some(ReturnFocus {
                row: entry_id(), row_index: Some(3), scroll: 24.0, scroll_target: 38.0,
            }));
            assert_eq!(nav.back(), None);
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
        crate::builtin::with_language(i18n::Lang::English, || {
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
            crate::test_textures::finish_frame(&ctx, &mut output);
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
        });
    }

    #[test]
    fn w52_m28e_network_details_offline_return_wired_handoff_incomplete_dhcp_and_short_screen() {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        crate::builtin::with_language(i18n::Lang::English, || {
            let old_dns = vec![
                "2001:db8:ffff:abcf:1234:5678:9abc:0001".to_owned(),
                "fe80::53".to_owned(),
            ];
            let empty_dns: Vec<String> = Vec::new();
            let old_status = format!(
                "{} · ExampleWiFi (82%) · {} · {}: {}",
                t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Connected"),
            );
            let old_v6 = CachedIpv6 {
                device: Some("wlan-old"),
                address: Some(("2001:db8:ffff:abcf:1234:5678:9abc:def0".parse().unwrap(), 64)),
                gateway: Some("fe80::1".parse().unwrap()),
            };
            let mut wifi = fixture(&old_dns);
            wifi.status_label = Some(&old_status);

            let wired_no_net = EthernetReadback {
                status: EthernetStatus::NoInternet,
                routes: Some(EthernetRoutes {
                    device: Some("eth-fixture".into()),
                    ipv4: "198.51.100.20/24".into(),
                    gateway4: String::new(),
                    ipv6: None,
                    gateway6: None,
                    dns: vec!["198.51.100.53".into()],
                    dns_report_complete: true,
                    link_rate_kbps: Some(1_000_000),
                    reachability: EthernetReachability::NoInternet,
                }),
            };

            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
            let pane = Rect::from_min_size(pos2(180.0, 16.0), vec2(176.0, 128.0));
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            settings_paint::publish_native_text_scale(&ctx, 150);
            let mut focus = Focus::default();

            // Frame 1: Wi-Fi connected on short narrow scaled pane with long IPv6/DNS.
            focus.current = Some(info_id("ipv6"));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let res = draw_with_default_route_interfaces(
                    ui, &mut focus, pane, pane.x_range(), pane.top(), 1.42, true, Place::Page,
                    &wifi, Some(old_v6), Some(&wired_no_net), Some(866_700), None,
                    Some([Some("wlan-old"), Some("wlan-old")]),
                );
                assert_eq!(res.action, None);
                let (rect, _) = focus.focused().expect("ipv6 row focused");
                assert_eq!(rect.x_range(), pane.x_range());
                assert!(res.next_y > pane.bottom(), "tall details body scrolls within short pane");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for entry in &out.shapes {
                if let Shape::Text(text) = &entry.shape {
                    assert!(!text.galley.elided, "long address/label must wrap without eliding");
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(bounds.left() >= pane.left() - 1.0 && bounds.right() <= pane.right() + 1.0,
                        "wrapped text must not overflow short narrow pane: {:?}", bounds);
                }
            }

            // Frame 2: Switch to Wired without default route while Wi-Fi drops offline
            // with a stale old-device status label still attached.
            wifi.link = Link::Unknown;
            wifi.address_receipt_current = false;
            let [status, ssid, ip4, gw4, dns, _] = project_with_family(&wifi, old_v6.device, Some(old_v6));
            assert_eq!(status.value, t!("Unknown"));
            assert!(!status.value.contains("ExampleWiFi") && !status.value.contains("82%"));
            assert!([ssid, ip4, gw4, dns].iter().all(|row| row.value == t!("Unknown")));
            assert!(project_ipv6(&wifi, old_v6).iter().all(|row| row.value == t!("Unknown")));
            let wired_rows = ethernet_readouts(&wired_no_net);
            assert_eq!(wired_rows[0].value, t!("Connected without Internet"));
            assert_eq!(wired_rows[1].value, t!("No Internet access"));
            assert_eq!(wired_rows[2].value, "198.51.100.20/24");
            assert_eq!(wired_rows[3].value, t!("Unknown"));

            // Frame 3: Reconnect to same-SSID network with incomplete DHCP (link-local only,
            // no gateway/DNS) and stale Full reachability -> must not show Internet Connected.
            wifi.link = Link::Connected;
            wifi.address_receipt_current = true;
            wifi.addresses = Some(CachedAddresses {
                ipv4: "169.254.12.34/16",
                gateway: "",
                dns: &empty_dns,
            });
            let [status, ssid, ip4, gw4, dns, _] = project_with_family(&wifi, Some("wlan-new"), None);
            assert_eq!(
                status.value,
                format!(
                    "{} · ExampleWiFi (82%) · {} · {}: {}",
                    t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"),
                ),
            );
            assert_eq!(ssid.value, "ExampleWiFi");
            assert_eq!(ip4.value, "169.254.12.34/16");
            assert_eq!(gw4.value, t!("Unknown"));
            assert_eq!(dns.value, t!("Unknown"));

            // Frame 4: Leave after going offline and return to Details -> clean visit, no leak.
            let mut nav = Navigation::default();
            assert!(nav.enter(true, Some(2), 40.0, 40.0));
            nav.bind_visit((1, 1));
            assert!(nav.current_visit((1, 1)));
            let ret = nav.back().expect("return pose");
            assert_eq!(ret.row, entry_id());
            assert!(nav.enter(true, Some(2), ret.scroll, ret.scroll_target));
            nav.bind_visit((1, 2));
            assert!(!nav.current_visit((1, 1)));
            assert!(nav.current_visit((1, 2)));
            wifi.link = Link::Disconnected;
            wifi.address_receipt_current = false;
            focus.current = Some(back_id());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let res = draw_with_default_route_interfaces(
                    ui, &mut focus, pane, pane.x_range(), pane.top(), 1.42, true, Place::Page,
                    &wifi, None, Some(&wired_no_net), None, None, Some([None, None]),
                );
                assert_eq!(res.action, None);
                assert_eq!(focus.current, Some(back_id()));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!out.shapes.iter().any(|s| has_value(&s.shape, "ExampleWiFi")
                || has_value(&s.shape, "169.254.12.34/16")));
        });
    }

    #[test]
    fn m52f_cn_ssid_and_long_ipv6_after_same_owner_roam_keep_current_leaf_and_back() {
        use crate::bigpicture::system::net_diag::{
            default_network_details::{self, Wifi}, HttpProxyState, ScopedWifiReadback,
            WifiBroadcast, WifiConnectionDetail, WifiIpv6Readback, WifiNetworkDetails,
            WifiReachability, EthernetRoutes,
        };
        use std::time::{Duration,Instant};
        use egui::{Pos2,Shape,vec2};
        crate::builtin::with_language(i18n::Lang::English, || {
            let ssid="\u{6d4b}\u{8bd5}\u{65e0}\u{7ebf}\u{7f51}\u{7edc}\u{540c}\u{540d}A";
            let device="wlan-fixture";
            let long_ipv6="2001:db8:abcd:ffff:eeee:dddd:cccc:10";
            let old_rates=WifiLinkRates{tx_kbps:Some(866_700),rx_kbps:None};
            let old=ScopedWifiReadback{
                network:WifiNetworkDetails{detail:WifiConnectionDetail{
                    device:device.into(),ssid:"old profile".into(),ip4_address:"192.0.2.27/24".into(),
                    gateway:"192.0.2.1".into(),dns:vec!["192.0.2.53".into()],
                    directional_link_rates:Some(old_rates),..Default::default()
                },proxy:HttpProxyState::Automatic},
                ap:Some(WifiBroadcast{ssid:ssid.into(),signal:Some(93)}),
                ipv6:WifiIpv6Readback::default(),
                link_rate_kbps:None,reachability:WifiReachability::Full,
            };
            let mut new=old.clone();
            new.network.detail.ip4_address.clear();
            new.network.detail.gateway.clear();
            new.network.detail.dns=(0x51..=0x57).map(|n|format!("2001:db8:abcd:ffff:eeee:dddd:cccc:{n:x}"))
                .chain(["fe80::53".to_owned()]).collect();
            new.network.detail.directional_link_rates=Some(WifiLinkRates{tx_kbps:None,rx_kbps:Some(120_500)});
            new.network.proxy=HttpProxyState::NotConfigured;
            new.ap.as_mut().unwrap().signal=Some(17);
            new.ipv6=WifiIpv6Readback{address:Some((long_ipv6.parse().unwrap(),64)),gateway:Some("fe80::2".parse().unwrap())};
            let wired=EthernetReadback{status:EthernetStatus::Connected,routes:Some(EthernetRoutes{
                device:Some("eth-fixture".into()),ipv4:"198.51.100.12/24".into(),gateway4:"198.51.100.1".into(),
                dns:vec!["198.51.100.53".into()],reachability:EthernetReachability::Full,..Default::default()
            })};
            let opened=Instant::now();
            let old=(old,opened);
            let new=(new,opened+Duration::from_millis(1));
            for (scale,pct) in [(1.0,100),(1.0,150),(1.42,150)] {
                let ctx=egui::Context::default();ui::install_fonts(&ctx);
                settings_paint::publish_native_text_scale(&ctx,pct);
                let mut textures=crate::test_textures::FrameTextures::default();
                let mut navigation=Navigation::default();
                assert!(navigation.enter(true,Some(4),26.0,38.0));
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(640.0,2500.0));
                let pane=Rect::from_min_size(pos2(20.0,10.0),vec2(220.0,2450.0));
                for (stage,link,busy,readback) in [
                    (0,Wifi::Connected,false,Some(&old.0)),
                    (1,Wifi::Connected,true,Some(&old.0)),
                    (2,Wifi::Disconnected,false,Some(&old.0)),
                    (3,Wifi::Connected,false,ScopedWifiReadback::for_visit(Some(&old),opened)),
                    (4,Wifi::Connected,false,ScopedWifiReadback::for_visit(Some(&new),opened)),
                ]{
                    let (root,receipt)=default_network_details::project_bound(link,busy,readback);
                    let dns:Vec<_>=root.dns.iter().map(|v|(*v).to_owned()).collect();
                    let known=receipt.is_some();
                    let status=root.ssid.map(|name|format!("{} \u{b7} {name} ({}%) \u{b7} {} \u{b7} {}: {}",
                        t!("Connected"),receipt.unwrap().ap.as_ref().unwrap().signal.unwrap(),t!("Wi-Fi"),t!("Internet"),t!("Connected")));
                    let snapshot=CachedNetwork{
                        link:if root.link==Wifi::Connected{Link::Connected}else{Link::Unknown},
                        status_label:status.as_deref(),observed_ssid:root.ssid,cache_active_ssid:root.ssid,
                        cache_unsettled:busy,address_receipt_current:known,
                        addresses:known.then_some(CachedAddresses{ipv4:root.ipv4.unwrap_or_default(),gateway:root.gateway.unwrap_or_default(),dns:&dns}),
                        clock_status:None,
                    };
                    let v6=receipt.map(|group|CachedIpv6{device:Some(group.network.detail.device.as_str()),address:group.ipv6.address,gateway:group.ipv6.gateway}).unwrap_or_default();
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                        let layout=prepare_network_details(ui,pane,pane.x_range(),scale,&snapshot,Some(v6),Some(&wired),
                            None,receipt.and_then(|g|g.network.detail.directional_link_rates),
                            Some([(Some("eth-fixture"),false),(Some(device),false)]),root.no_dns_reported);
                        let row=|key|layout.rows.iter().find(|(r,_,_)|r.key==key).unwrap();
                        assert_eq!(row("wired-ipv4").0.value,"198.51.100.12/24");
                        assert_eq!(row("wired-gw4").0.value,"198.51.100.1");
                        assert_eq!(row("wired-dns").0.value,"198.51.100.53");
                        assert_eq!(row("gw").0.value,t!("Unknown"));
                        assert_eq!(row("ssid").0.value,if known{ssid}else{t!("Unknown")});
                        let old=stage==0;let fresh=stage==4;
                        assert_eq!(row("ipv4").0.value,if old{"192.0.2.27/24"}else{"Unknown"});
                        assert_eq!(row("ipv6").0.value,if fresh{format!("{long_ipv6}/64")}else{"Unknown".to_owned()});
                        assert_eq!(row("gw6").0.value,if fresh{"fe80::2%wlan-fixture"}else{"Unknown"});
                        assert_eq!(row("wifi-rate").0.value,if old{"Transmit: 866.7 Mbit/s"}else if fresh{"Receive: 120.5 Mbit/s"}else{"Unknown"});
                        assert_eq!(row("status").0.value.contains("(93%)"),old);
                        assert_eq!(row("status").0.value.contains("(17%)"),fresh);
                        let painter=ui.painter().with_clip_rect(pane);
                        for (_,measured,r) in &layout.rows {
                            let rect=r.translate(vec2(0.0,pane.top()));
                            assert!(measured.value.size().x <= rect.width()-2.0*measured.inset+0.5);
                            assert!(measured.value_top+measured.value.size().y<=rect.height()+0.5);
                            measured.paint(&painter,rect);
                        }
                    });
                    textures.finish(&mut out);
                    let painted=|needle:&str|out.shapes.iter().any(|shape|matches!(&shape.shape,Shape::Text(text) if text.galley.job.text==needle&&!text.galley.elided));
                    assert_eq!(painted("192.0.2.53"),stage==0);
                    assert_eq!(painted(ssid),known);
                    assert!(painted("198.51.100.53"));
                    if stage==4 {
                        let dns_shape=out.shapes.iter().find_map(|shape|match &shape.shape{
                            Shape::Text(text) if text.galley.job.text.contains("fe80::53%wlan-fixture") => Some(text),
                            _=>None
                        }).expect("fresh complete resolver list");
                        assert!(dns_shape.galley.rows.len()>1 && !dns_shape.galley.elided);
                    }
                }
                assert!(navigation.is_open(),"refresh is not a back action");
                assert_eq!(navigation.back(),Some(ReturnFocus{row:entry_id(),row_index:Some(4),scroll:26.0,scroll_target:38.0}));
                assert_eq!(navigation.back(),None);
            }
        });
    }

    #[test]
    fn m49u_adapter_switch_keeps_details_from_only_the_current_receipt() {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        use egui::{Pos2, Shape, vec2};

        crate::builtin::with_language(i18n::Lang::English, || {
            let dns_a = vec!["192.0.2.53".to_owned()];
            let dns_b = vec!["fe80::53".to_owned()];
            let wired = EthernetReadback {
                status: EthernetStatus::Connected,
                routes: Some(EthernetRoutes {
                    device: Some("wired-fixture".into()),
                    ipv4: "198.51.100.20/24".into(),
                    gateway4: "198.51.100.1".into(),
                    dns: vec!["198.51.100.53".into()],
                    reachability: EthernetReachability::Full,
                    ..Default::default()
                }),
            };
            let ssid = "same synthetic network";
            let old_status = format!(
                "{} \u{b7} {ssid} (74%) \u{b7} {} \u{b7} {}: {}",
                t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Connected"),
            );
            let defaults = [
                (Some("wired-fixture"), false),
                (Some("wifi-b-fixture"), false),
            ];
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 2600.0));
            let pane = Rect::from_min_size(pos2(30.0, 10.0), vec2(420.0, 2400.0));

            for (scale, pct) in [(1.0, 100), (1.42, 142), (1.5, 150)] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                settings_paint::publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();

                // A valid old group; withdrawn receipt during adapter switch;
                // an explicit disconnection; IPv6-only B using the same SSID.
                for step in 0..4 {
                    let fresh_b = step == 3;
                    let current = matches!(step, 0 | 3);
                    let wifi = CachedNetwork {
                        link: if step == 2 { Link::Disconnected } else { Link::Connected },
                        status_label: (!fresh_b).then_some(old_status.as_str()),
                        observed_ssid: Some(ssid),
                        cache_active_ssid: Some(ssid),
                        cache_unsettled: false,
                        address_receipt_current: current,
                        addresses: Some(CachedAddresses {
                            ipv4: if fresh_b { "" } else { "192.0.2.27/24" },
                            gateway: if fresh_b { "" } else { "192.0.2.1" },
                            dns: if fresh_b { &dns_b } else { &dns_a },
                        }),
                        clock_status: None,
                    };
                    let ipv6 = CachedIpv6 {
                        device: Some(if fresh_b { "wifi-b-fixture" } else { "wifi-a-fixture" }),
                        address: Some((
                            if fresh_b { "2001:db8:2::7" } else { "2001:db8:1::7" }
                                .parse().unwrap(),
                            64,
                        )),
                        gateway: Some("fe80::1".parse().unwrap()),
                    };
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let layout = prepare_network_details(
                            ui, pane, pane.x_range(), scale, &wifi, Some(ipv6), Some(&wired),
                            None, Some(WifiLinkRates {
                                tx_kbps: Some(if fresh_b { 420_000 } else { 866_700 }),
                                rx_kbps: None,
                            }),
                            Some(defaults), false,
                        );
                        let row = |key| {
                            layout.rows.iter().find(|(r, _, _)| r.key == key).unwrap()
                        };
                        assert_eq!(row("wired-ipv4").0.value, "198.51.100.20/24");
                        assert_eq!(row("wired-gw4").0.value, "198.51.100.1");
                        assert_eq!(row("wired-dns").0.value, "198.51.100.53");
                        assert_eq!(row("gw").0.value, t!("Unknown"), "wired owns IPv4 default");
                        assert_eq!(row("status").0.value, match step {
                            0 => old_status.as_str(),
                            1 => "Connected \u{b7} Wi-Fi \u{b7} Internet: Unknown",
                            2 => "Disconnected",
                            _ => t!("Connected"),
                        });
                        assert_eq!(row("ssid").0.value, if current { ssid } else { t!("Unknown") });
                        for (key, a, b) in [
                            ("ipv4", "192.0.2.27/24", "Unknown"),
                            ("ipv6", "2001:db8:1::7/64", "2001:db8:2::7/64"),
                            ("gw6", "Unknown", "fe80::1%wifi-b-fixture"),
                            ("dns", "192.0.2.53", "fe80::53%wifi-b-fixture"),
                            ("wifi-rate", "Transmit: 866.7 Mbit/s", "Transmit: 420 Mbit/s"),
                        ] {
                            assert_eq!(row(key).0.value, match step { 0 => a, 3 => b, _ => "Unknown" },
                                "stage {step} {key} at scale {scale}");
                        }
                        let painter = ui.painter().with_clip_rect(pane);
                        for (_, measured, rect) in &layout.rows {
                            measured.paint(&painter, rect.translate(vec2(0.0, pane.top())));
                        }
                    });
                    textures.with_frame(&mut out, |_, output| {
                        let painted = |needle| output.shapes.iter().any(|item| {
                            matches!(&item.shape, Shape::Text(text)
                                if item.clip_rect == pane && text.galley.job.text == needle
                                    && !text.galley.elided)
                        });
                        assert!(painted("198.51.100.53"));
                        assert_eq!(painted("192.0.2.53"), step == 0);
                        assert_eq!(painted("fe80::53%wifi-b-fixture"), fresh_b);
                        assert_eq!(painted("Transmit: 866.7 Mbit/s"), step == 0);
                        assert_eq!(painted("Transmit: 420 Mbit/s"), fresh_b);
                    });
                }
            }
        });
    }

    #[test]
    fn m48p_network_leaf_wired_to_addressless_wifi_to_ipv6_retires_old_paint() {
        crate::builtin::with_language(i18n::Lang::English, || {
        use crate::bigpicture::system::net_diag::EthernetRoutes;
        use egui::{Pos2, Shape, vec2};
        let ssid = "公共图书馆访客无线";
        let dns = (1..=8)
            .map(|n| format!("2001:db8:deaf:abcf:1234:5678:9abc:{n}"))
            .collect::<Vec<_>>();
        let old_dns = vec!["198.51.100.53".to_owned()];
        let eth = EthernetReadback {
            status: EthernetStatus::Connected,
            routes: Some(EthernetRoutes {
                device: Some("eth-fixture".into()),
                ipv4: "198.51.100.40/24".into(),
                gateway4: "198.51.100.1".into(),
                ipv6: None,
                gateway6: None,
                dns: old_dns.clone(),
                dns_report_complete: true,
                link_rate_kbps: Some(1_000_000),
                reachability: EthernetReachability::Full,
            }),
        };
        let ipv6 = CachedIpv6 {
            address: Some(("2001:db8::d00d".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()),
            device: Some("wlan-fixture"),
        };

        for (dpr, scale, pct) in [(1.0, 1.0, 100), (1.42, 1.42, 142), (1.5, 1.5, 150)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            settings_paint::publish_native_text_scale(&ctx, pct);
            let pane = Rect::from_min_size(pos2(50.0, 20.0), vec2(176.0, 126.0));
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
            let input = || {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                    Some(dpr);
                raw
            };
            let mut nav = Navigation::default();
            assert!(nav.enter(true, Some(7), 54.0, 61.0));
            nav.bind_visit((4, 9));
            for step in 0..4 {
                let active_wifi = step != 0;
                let wifi = CachedNetwork {
                    link: if active_wifi { Link::Connected } else { Link::Unknown },
                    status_label: None,
                    observed_ssid: active_wifi.then_some(ssid),
                    cache_active_ssid: active_wifi.then_some(ssid),
                    cache_unsettled: false,
                    address_receipt_current: step == 2,
                    addresses: Some(CachedAddresses { ipv4: "", gateway: "", dns: &dns }),
                    clock_status: None,
                };
                let mut out = ctx.run_ui(input(), |ui| {
                    let scroll = nav.scroll_body(ui, pane, true, 18.0);
                    assert!(scroll.interactive);
                    assert_eq!(scroll.delta, if step == 0 { 0.0 } else { 18.0 },
                        "the first paint cannot consume a previous visit's input");
                    assert!(scroll.drag.is_none());
                    let layout = prepare_network_details(
                        ui, pane, pane.x_range(), scale, &wifi, Some(ipv6),
                        (step == 0).then_some(&eth), None, None, None, false,
                    );
                    let row = |key| layout.rows.iter().find(|(r, _, _)| r.key == key).unwrap();
                    assert_eq!(row("ipv4").0.value, t!("Unknown"));
                    assert_eq!(row("gw").0.value, t!("Unknown"));
                    let (name, name_layout, name_rect) = row("ssid");
                    assert_eq!(name.value.as_str(), if step == 2 { ssid } else { t!("Unknown") });
                    assert_eq!(name_layout.value.job.text, name.value);
                    assert!(!name_layout.value.elided);
                    assert!(name_layout.value.rect.width() <= name_rect.width() - 2.0 * name_layout.inset + 1.0);
                    assert_eq!(row("ipv6").0.value.as_str(),
                        if step == 2 { "2001:db8::d00d/64" } else { t!("Unknown") });
                    assert_eq!(row("gw6").0.value.as_str(),
                        if step == 2 { "fe80::1%wlan-fixture" } else { t!("Unknown") });
                    if step == 0 {
                        assert_eq!(row("wired-ipv4").0.value, "198.51.100.40/24");
                        assert_eq!(row("wired-dns").0.value, "198.51.100.53");
                    } else {
                        assert!(layout.rows.iter().all(|(r, _, _)| !r.key.starts_with("wired-")));
                    }
                    let (r, measured, bounds) = row("dns");
                    assert_eq!(r.value, if step == 2 { dns.join(", ") } else { t!("Unknown").to_owned() });
                    assert_eq!(measured.value.job.text, r.value);
                    assert!(!measured.value.elided);
                    assert!(measured.value.rect.width() <= bounds.width() - 2.0 * measured.inset + 1.0,
                        "DNS exceeded the padded width at DPR {dpr}");
                    if step == 2 {
                        assert!(measured.value.rows.len() >= 8);
                        let mut offset = bounds.top();
                        let tail = bounds.bottom() - pane.height();
                        for _ in 0..32 {
                            let origin = pane.top() - offset;
                            let top = bounds.translate(vec2(0.0, origin));
                            match readout_page_scroll(top, pane, origin, measured.page_overlap()) {
                                Some(next) => {
                                    assert!(next > offset && next <= tail + 0.5);
                                    offset = next;
                                }
                                None => break,
                            }
                        }
                        assert!((offset - tail).abs() <= 0.5, "the final DNS line was not reached");
                    }
                    let rect = bounds.translate(vec2(0.0, pane.top() - bounds.top()));
                    let painter = ui.painter().with_clip_rect(pane);
                    measured.paint(&painter, rect);
                    assert!(nav.current_visit((4, 9)));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Text(s)
                    if s.galley.job.text == (if step == 2 { dns.join(", ") } else { t!("Unknown").to_owned() })
                        && shape.clip_rect == pane)));
            }
            let back = nav.back().expect("original Internet row and scroll restored");
            assert_eq!(back, ReturnFocus { row: entry_id(), row_index: Some(7), scroll: 54.0, scroll_target: 61.0 });
            assert!(!nav.is_open());
        }
        });
    }

    #[test]
    fn m29p_ethernet_reads_portal_limited_and_full_from_selected_port() {
        use crate::bigpicture::system::net_diag::{
            EthernetWitness, ethernet_samples, project_ethernet,
        };

        crate::builtin::with_language(i18n::Lang::English, || {
            const PORT_A: &str = concat!(
                "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
                "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/5\n",
                "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/8\n",
                "IP4.ADDRESS[1]:192.0.2.10/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n",
            );
            const PORT_B_OTHER: &str = concat!(
                "GENERAL.DEVICE:usb-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
                "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/6\n",
                "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/12\n",
                "IP4.ADDRESS[1]:198.51.100.20/24\nIP4.GATEWAY:198.51.100.1\nIP4.DNS[1]:198.51.100.53\n",
            );
            const REPLACEMENT_SAME_NAME: &str = concat!(
                "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
                "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/9\n",
                "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/99\n",
                "IP4.ADDRESS[1]:203.0.113.40/24\n",
            );

            let witness_v4 = |carrier, default4, connectivity| EthernetWitness {
                carrier,
                ip4: Some("/org/freedesktop/NetworkManager/IP4Config/10".into()),
                ip6: None,
                default4,
                default6: false,
                connectivity,
            };

            let mut sample = ethernet_samples(PORT_A).unwrap();
            sample[0].routes.link_rate_kbps = Some(1_000_000);

            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 1200.0));
            let pane = Rect::from_min_size(pos2(160.0, 16.0), vec2(440.0, 1120.0));
            let mut focus = Focus::default();
            let wifi_off = CachedNetwork {
                link: Link::Disconnected,
                status_label: None,
                observed_ssid: None,
                cache_active_ssid: None,
                cache_unsettled: false,
                address_receipt_current: false,
                addresses: None,
                clock_status: None,
            };

            // Selected-port transition: [2, 0] Portal -> [3, 0] Limited -> [4, 0] Full.
            // Physical link stays Connected while wired Internet distinguishes each state.
            for (connectivity, expected_reach, expected_label) in [
                ([2, 0], EthernetReachability::Portal, t!("Captive portal")),
                ([3, 0], EthernetReachability::Limited, t!("Limited Internet access")),
                ([4, 0], EthernetReachability::Full, t!("Connected")),
            ] {
                let projected = project_ethernet(
                    sample.clone(),
                    vec![witness_v4(true, true, connectivity)],
                ).unwrap();
                assert_eq!(projected.status, EthernetStatus::Connected);
                let routes = projected.routes.as_ref().unwrap();
                assert_eq!(routes.reachability, expected_reach);
                assert_eq!(ethernet_internet_status(&projected), expected_label);

                let rows = ethernet_readouts(&projected);
                assert_eq!(rows[0].key, "wired-status");
                assert_eq!(rows[0].value, t!("Connected"));
                assert_eq!(rows[1].key, "wired-internet");
                assert_eq!(rows[1].label, route_label(t!("Ethernet"), t!("Internet")));
                assert_eq!(rows[1].value, expected_label);
                assert_eq!(rows[6].value, "192.0.2.53");
                assert_eq!(rows[7].value, "1000 Mbit/s");

                focus.current = Some(info_id("wired-internet"));
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        focus.begin(ui, None, false);
                        let res = draw_with_default_route_interfaces(
                            ui, &mut focus, pane, pane.x_range(), pane.top(), 1.0, true, Place::Page,
                            &wifi_off, None, Some(&projected), None, None, Some([Some("eth-fixture"), None]),
                        );
                        assert_eq!(res.action, None);
                    },
                );
                let expected_heading = format!("{} (eth-fixture)", route_label(t!("Ethernet"), t!("Internet")));
                textures.with_frame(&mut out, |frame, output| {
                    let atlas = frame.image(egui::TextureId::default())
                        .expect("egui font atlas texture uploaded");
                    assert!(atlas.size[0] > 0 && atlas.size[1] > 0);
                    assert!(output.shapes.iter().any(|s| has_value(&s.shape, &expected_heading)));
                    assert!(output.shapes.iter().any(|s| has_value(&s.shape, expected_label)));
                });
            }

            // Same-family usable address gate: IPv4 connectivity without a usable IPv4 address
            // cannot borrow an IPv6 address, and link-local IPv4 cannot claim Full Internet.
            let v6_only_raw = concat!(
                "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
                "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/5\n",
                "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/8\n",
                "IP6.ADDRESS[1]:2001:db8::2/64\n",
            );
            let v6_only_sample = ethernet_samples(v6_only_raw).unwrap();
            for connectivity in [[2, 0], [3, 0], [4, 0]] {
                let projected = project_ethernet(
                    v6_only_sample.clone(),
                    vec![EthernetWitness {
                        carrier: true,
                        ip4: None,
                        ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()),
                        default4: false,
                        default6: true,
                        connectivity,
                    }],
                ).unwrap();
                assert_eq!(projected.status, EthernetStatus::Connected);
                assert_eq!(projected.routes.as_ref().unwrap().reachability, EthernetReachability::Unknown);
                assert_eq!(ethernet_internet_status(&projected), t!("Unknown"));
            }
            let v6_full = project_ethernet(
                v6_only_sample,
                vec![EthernetWitness {
                    carrier: true,
                    ip4: None,
                    ip6: Some("/org/freedesktop/NetworkManager/IP6Config/20".into()),
                    default4: false,
                    default6: true,
                    connectivity: [0, 4],
                }],
            ).unwrap();
            assert_eq!(v6_full.routes.as_ref().unwrap().reachability, EthernetReachability::Full);
            assert_eq!(ethernet_internet_status(&v6_full), t!("Connected"));

            let ll_raw = PORT_A.replace("192.0.2.10/24", "169.254.10.2/16");
            let ll_sample = ethernet_samples(&ll_raw).unwrap();
            let ll_full = project_ethernet(ll_sample.clone(), vec![witness_v4(true, true, [4, 0])]).unwrap();
            assert_eq!(ll_full.routes.as_ref().unwrap().reachability, EthernetReachability::Unknown);
            let ll_limited = project_ethernet(ll_sample, vec![witness_v4(true, true, [3, 0])]).unwrap();
            assert_eq!(ll_limited.routes.as_ref().unwrap().reachability, EthernetReachability::Limited);

            // Multi-port: competing defaults yield Unknown without borrowing another port's DNS/speed;
            // a single default port reports ONLY that selected port's Portal/DNS/speed.
            let mut two = ethernet_samples(&format!("{PORT_A}{PORT_B_OTHER}")).unwrap();
            two[0].routes.link_rate_kbps = Some(1_000_000);
            two[1].routes.link_rate_kbps = Some(100_000);
            let ambiguous = project_ethernet(
                two.clone(),
                vec![witness_v4(true, true, [4, 0]), witness_v4(true, true, [2, 0])],
            ).unwrap();
            assert_eq!(ambiguous.status, EthernetStatus::Connected);
            assert!(ambiguous.routes.is_none());
            assert_eq!(ethernet_internet_status(&ambiguous), t!("Unknown"));
            let ambig_rows = ethernet_readouts(&ambiguous);
            assert!(ambig_rows[1..].iter().all(|row| row.value == t!("Unknown")));

            let selected_b = project_ethernet(
                two,
                vec![witness_v4(true, false, [4, 0]), witness_v4(true, true, [2, 0])],
            ).unwrap();
            assert_eq!(selected_b.routes.as_ref().unwrap().device.as_deref(), Some("usb-fixture"));
            assert_eq!(ethernet_internet_status(&selected_b), t!("Captive portal"));
            let sel_rows = ethernet_readouts(&selected_b);
            assert_eq!(sel_rows[1].value, t!("Captive portal"));
            assert_eq!(sel_rows[6].value, "198.51.100.53");
            assert_eq!(sel_rows[7].value, "100 Mbit/s");

            // Unplug revokes routes, reachability, DNS and speed; focus moves safely off wired-internet.
            let unplugged = project_ethernet(
                sample,
                vec![witness_v4(false, true, [4, 4])],
            ).unwrap();
            assert_eq!(unplugged.status, EthernetStatus::Disconnected);
            assert!(unplugged.routes.is_none());
            assert_eq!(ethernet_internet_status(&unplugged), t!("Unknown"));
            assert_eq!(ethernet_readouts(&unplugged).len(), 1);
            assert_eq!(
                retired_route_focus(Some(info_id("wired-internet")), true, Some(&unplugged), true),
                Some(info_id("wired-status")),
            );

            // Replug another interface with the SAME name (`eth-fixture`) and unknown evidence ([0, 0]):
            // wired Internet is Unknown and old DNS/speed are completely gone.
            // An explicitly foreign resolver does not authenticate an empty local list.
            let partial = format!("{REPLACEMENT_SAME_NAME}IP6.DNS[1]:fe80::53%usb-fixture\n");
            let replug_sample = ethernet_samples(&partial).unwrap();
            let replugged = project_ethernet(
                replug_sample,
                vec![witness_v4(true, false, [0, 0])],
            ).unwrap();
            assert_eq!(replugged.status, EthernetStatus::Connected);
            assert_eq!(ethernet_internet_status(&replugged), t!("Unknown"));
            let replug_rows = ethernet_readouts(&replugged);
            assert_eq!(replug_rows[0].value, t!("Connected"));
            assert_eq!(replug_rows[1].value, t!("Unknown"));
            assert_eq!(replug_rows[2].value, "203.0.113.40/24");
            assert_eq!(replug_rows[6].value, t!("Unknown"));
            assert_eq!(replug_rows[7].value, t!("Unknown"));
            assert!(!replug_rows.iter().any(|row| row.value.contains("192.0.2.53") || row.value.contains("1000 Mbit/s")));
            // A fresh, complete empty lease is a different result even when its
            // connectivity is still unknown. Neither visit can reuse the old port.
            let fresh = project_ethernet(
                ethernet_samples(REPLACEMENT_SAME_NAME).unwrap(),
                vec![witness_v4(true, false, [0, 0])],
            ).unwrap();
            let fresh_rows = ethernet_readouts(&fresh);
            assert_eq!(fresh_rows[1].value, t!("Unknown"));
            assert_eq!(fresh_rows[2].value, "203.0.113.40/24");
            assert_eq!(fresh_rows[6].value, t!("Not reported"));
            assert_eq!(fresh_rows[7].value, t!("Unknown"));
        });
    }

    #[test]
    fn m54l_unicode_distinct_connection_and_locale_error_never_reuse_retired_detail() {
        use egui::{Pos2, Shape, vec2};
        // Two visually similar networks are separate broadcast byte identities.
        // The decomposed name is near the byte limit, not a normalized alias.
        let a = "Cafe\u{e9}-01234567890123456789012";
        let b = "Cafee\u{301}-01234567890123456789012";
        assert_ne!(a, b);
        assert!(valid_broadcast_ssid(a) && valid_broadcast_ssid(b));
        let old_dns = vec!["192.0.2.53".to_owned()];
        let new_dns = vec!["2001:db8:2::53".to_owned(), "fe80::53".to_owned()];
        let old_v6 = CachedIpv6 { address: Some(("2001:db8:1::7".parse().unwrap(), 64)),
            gateway: Some("fe80::1".parse().unwrap()), device: Some("wifi-a-fixture") };
        let new_v6 = CachedIpv6 { address: Some(("2001:db8:2::7".parse().unwrap(), 64)),
            gateway: Some("fe80::2".parse().unwrap()), device: Some("wifi-b-fixture") };
        // This is the actual closed native delimiter (U+00B7), not the
        // mojibake U+8DEF that makes a valid current label look untrusted.
        let other_locale_error = crate::builtin::with_language(i18n::Lang::English, || {
            let label = format!("{} \u{00b7} {} \u{00b7} {}: {}", t!("Adapter unavailable"), t!("Wi-Fi"),
                t!("Internet"), t!("Unknown"));
            assert_eq!(split_reachability_status(&label), Some((t!("Adapter unavailable"), t!("Unknown"))));
            label
        });
        for language in [i18n::Lang::French, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                let old_status = format!("{} \u{00b7} {a} (99%) \u{00b7} {} \u{00b7} {}: {}",
                    t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Connected"));
                let new_status = format!("{} \u{00b7} {b} (74%) \u{00b7} {} \u{00b7} {}: {}",
                    t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Connected"));
                assert!(current_connected_status(&old_status, Some(a), true));
                assert!(current_connected_status(&new_status, Some(b), true));
                assert!(!current_connected_status(&old_status, Some(b), true));
                assert!(!current_connected_status(&new_status, Some(b), false));
                let malformed = old_status.replace('\u{00b7}', "\u{8def}");
                assert!(!current_connected_status(&malformed, Some(a), true),
                    "do not accept the corrupted separator as native grammar");
                let unknown_status = format!("{} \u{00b7} {} \u{00b7} {}: {}",
                    t!("Connected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"));
                let pending_status = format!("{} \u{00b7} {} \u{00b7} {}: {}",
                    t!("Wi-Fi operation pending"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"));
                let disconnected_status = format!("{} \u{00b7} {} \u{00b7} {}: {}",
                    t!("Disconnected"), t!("Wi-Fi"), t!("Internet"), t!("Unknown"));
                for (scale, pct) in [(1.0, 100), (1.42, 150), (1.5, 150)] {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    settings_paint::publish_native_text_scale(&ctx, pct);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut nav = Navigation::default();
                    assert!(nav.enter(true, Some(6), 43.0, 59.0));
                    nav.bind_visit((12, 7));
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 2400.0));
                    let pane = Rect::from_min_size(pos2(20.0, 10.0), vec2(220.0, 2300.0));
                    for step in 0..7 {
                        // A current receipt, then selection B while A is still
                        // cached; new B, busy B, stale-language error, real disconnect,
                        // then B with exact same bytes but expired address receipt.
                        let fresh = step == 2 || step == 3 || step == 6;
                        let authorized = step == 0 || step == 2;
                        let snapshot = CachedNetwork {
                            link: if step < 4 || step == 6 { Link::Connected } else { Link::Unknown },
                            status_label: Some(match step {
                                3 => pending_status.as_str(),
                                4 => other_locale_error.as_str(),
                                5 => disconnected_status.as_str(),
                                6 => new_status.as_str(),
                                _ => old_status.as_str(),
                            }),
                            observed_ssid: Some(if step == 0 { a } else { b }),
                            cache_active_ssid: Some(if fresh { b } else { a }),
                            cache_unsettled: step == 3,
                            // Even a true receipt bit cannot repair mismatched bytes;
                            // even exact B bytes cannot repair expired proof.
                            address_receipt_current: step != 6,
                            addresses: Some(CachedAddresses {
                                ipv4: if fresh { "198.51.100.7/24" } else { "192.0.2.7/24" },
                                gateway: if fresh { "198.51.100.1" } else { "192.0.2.1" },
                                dns: if fresh { &new_dns } else { &old_dns },
                            }),
                            clock_status: None,
                        };
                        let mut output = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            let owner = if fresh { "wifi-b-fixture" } else { "wifi-a-fixture" };
                            // A reversed family/default handoff does not authorize
                            // the other route to inherit its gateway or resolver.
                            let defaults = [(Some(owner), false), (Some(owner), false)];
                            let layout = prepare_network_details(ui, pane, pane.x_range(), scale,
                                &snapshot, Some(if fresh { new_v6 } else { old_v6 }), None,
                                Some(if fresh { 120_500 } else { 866_700 }), None, Some(defaults), false);
                            let row = |key| layout.rows.iter().find(|(r, _, _)| r.key == key).unwrap();
                            assert_eq!(row("status").0.value, match step {
                                0 => old_status.as_str(), 1 | 2 | 6 => unknown_status.as_str(),
                                3 => t!("Wi-Fi operation pending"), 4 => t!("Unknown"),
                                _ => t!("Disconnected"),
                            });
                            assert_eq!(row("ssid").0.value, if step == 0 { a } else if step == 2 { b } else { t!("Unknown") });
                            assert_eq!(row("ipv4").0.value, if step == 0 { "192.0.2.7/24" } else if step == 2 { "198.51.100.7/24" } else { t!("Unknown") });
                            for key in ["gw", "ipv6", "gw6", "dns", "wifi-rate"] {
                                assert_eq!(row(key).0.value != t!("Unknown"), authorized, "step {step}: {key}");
                            }
                            let p = ui.painter().with_clip_rect(pane);
                            for (_, measured, bounds) in &layout.rows {
                                let bounds = bounds.translate(vec2(0.0, pane.top()));
                                assert!(measured.value.size().x <= bounds.width() - 2.0 * measured.inset + 0.5);
                                assert!(measured.value_top + measured.value.size().y <= bounds.height() + 0.5);
                                measured.paint(&p, bounds);
                            }
                            assert!(nav.current_visit((12, 7)));
                        });
                        textures.with_frame(&mut output, |_, frame| {
                            let paints = |value| frame.shapes.iter().any(|s| matches!(&s.shape,
                                Shape::Text(text) if text.galley.job.text == value && !text.galley.elided));
                            assert_eq!(paints(a), step == 0);
                            assert_eq!(paints(b), step == 2);
                            assert_eq!(paints("192.0.2.7/24"), step == 0);
                            assert_eq!(paints("192.0.2.53"), step == 0);
                            assert_eq!(paints("198.51.100.7/24"), step == 2);
                            assert_eq!(paints("2001:db8:2::53, fe80::53%wifi-b-fixture"), step == 2);
                        });
                    }
                    // Readout reflow never steals the original parent return.
                    assert_eq!(retired_route_focus(Some(info_id("default-iface6")), true, None, false),
                        Some(info_id("status")));
                    assert_eq!(nav.back(), Some(ReturnFocus {
                        row: entry_id(), row_index: Some(6), scroll: 43.0, scroll_target: 59.0,
                    }));
                    assert!(!nav.is_open());
                }
            });
        }
    }
    #[test]
    fn m56t_same_name_withdrawal_retires_long_ssid_page_before_new_visit() {
        // One long synthetic broadcast name, two independently witnessed
        // associations. Scan/card identity belongs to the Settings host;
        // a stale same-name cache must never acquire authority here.
        let ssid = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        let old_label = format!("{} \u{b7} {ssid} (91%)", t!("Connected"));
        let fresh_label = format!("{} \u{b7} {ssid} (13%)", t!("Connected"));
        let old_dns = vec!["192.0.2.53".to_owned()];
        let fresh_dns = vec!["198.51.100.53".to_owned()];
        let snapshot = |receipt, observed, label, fresh| CachedNetwork {
            link: Link::Connected,
            status_label: Some(label),
            observed_ssid: observed,
            cache_active_ssid: Some(ssid),
            cache_unsettled: false,
            address_receipt_current: receipt,
            addresses: Some(CachedAddresses {
                ipv4: if fresh { "198.51.100.27/24" } else { "192.0.2.27/24" },
                gateway: if fresh { "198.51.100.1" } else { "192.0.2.1" },
                dns: if fresh { &fresh_dns } else { &old_dns },
            }),
            clock_status: None,
        };
        let old = snapshot(true, Some(ssid), old_label.as_str(), false);
        let same_name_without_receipt = snapshot(false, Some(ssid), old_label.as_str(), false);
        let gone = snapshot(false, None, old_label.as_str(), false);
        let fresh = snapshot(true, Some(ssid), fresh_label.as_str(), true);
        for scale in [1.42_f32, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            settings_paint::publish_native_text_scale(&ctx, 150);
            let pane = Rect::from_min_size(pos2(90.0, 30.0), egui::vec2(110.0, 98.0));
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 400.0));
            let mut nav = Navigation::default();
            assert!(nav.enter(true, Some(3), 31.0, 48.0));
            nav.bind_visit((12, 19));

            let paint_page = |cached: &CachedNetwork<'_>, offset: f32| {
                let fields = project(cached);
                let mut next = None;
                let mut row = Rect::NOTHING;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let painter = ui.painter().with_clip_rect(pane);
                    let layout = ReadoutLayout::new(&painter, pane.x_range(), scale,
                        fields[1].label.as_ref(), &fields[1].value);
                    // The actual production row is scaled after measurement.
                    let origin = pane.top() - offset;
                    row = super::super::settings_detail_row(pane.x_range(), origin,
                        layout.row_height(60.0, scale), scale);
                    next = readout_page_scroll(row, pane, origin, layout.page_overlap());
                    assert!(!layout.value.elided);
                    assert!(layout.value.size().x <= pane.width() - 2.0 * layout.inset + 0.5);
                    assert!(layout.value_top + layout.value.size().y <= row.height() + 0.5);
                    if row.intersect(pane).is_positive() {
                        layout.paint(&painter.with_clip_rect(row.intersect(pane)), row);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (row, next, output.shapes)
            };

            let mut offset = 0.0;
            for page in 0..64 {
                let (row, next, shapes) = paint_page(&old, offset);
                let long = shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == ssid => Some((text, shape.clip_rect)),
                    _ => None,
                }).expect("current SSID is painted in its own clipped row");
                assert!(!long.0.galley.elided && long.0.galley.rows.len() > 1);
                if let Some(next) = next {
                    assert!(next > offset && next - offset < pane.height(),
                        "confirm paging must advance with overlap");
                    offset = next;
                } else {
                    assert!(page > 0 && row.bottom() <= pane.bottom() + 0.5);
                    let tail = long.0.pos.y + long.0.galley.rect.bottom();
                    assert!(tail > long.1.top() && tail <= long.1.bottom() + 0.5,
                        "the final SSID line is visible before the receipt is withdrawn");
                    break;
                }
                assert!(page < 63, "SSID paging must settle at the tail");
            }

            // The producer can revoke identity while still showing an
            // identically named AP in the list, or after that AP disappears.
            // Neither transition may paint old bytes or retain a paging target.
            for withdrawn in [&same_name_without_receipt, &gone] {
                let fields = project(withdrawn);
                assert_eq!(fields[0].value, t!("Connected"));
                assert!(fields[1..5].iter().all(|field| field.value == t!("Unknown")));
                let (_, stale_next, stale_shapes) = paint_page(withdrawn, offset);
                assert_eq!(stale_next, None, "the old long-row tail is no longer pageable");
                assert!(!stale_shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == ssid)));
                let (_, _, rebased) = paint_page(withdrawn, 0.0);
                assert!(rebased.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == t!("Unknown"))));
                assert!(nav.current_visit((12, 19)));
            }

            // Only a fresh independent proof authorizes the same-name display.
            let fields = project(&fresh);
            assert_eq!(fields[0].value, fresh_label);
            assert_eq!(fields[1].value, ssid);
            assert_eq!(fields[2].value, "198.51.100.27/24");
            assert_eq!(fields[4].value, "198.51.100.53");
            assert!(paint_page(&fresh, 0.0).1.is_some());
            assert_eq!(nav.back(), Some(ReturnFocus {
                row: entry_id(), row_index: Some(3), scroll: 31.0, scroll_target: 48.0,
            }));
            assert!(!nav.is_open());
            assert!(nav.back().is_none());
        }
    }
}
