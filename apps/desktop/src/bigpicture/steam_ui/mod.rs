//! SteamOS Game Mode 1:1 UI subsystem (`sp.css` / `sp.js` empirical spec).
//!
//! M1–M3 modules:
//! - [`glyphs`]: Vector-drawn `25px` SteamOS gamepad glyph engine.
//! - [`primitives`]: Custom `egui::Painter` SteamOS controls (`38x22` toggle,
//!   `6px + 24px` slim slider, `.FocusRing`, gradient hairline, capsule card,
//!   tab bar, slide drawer, scroll fades, buttons, `Field.Classic` rows, modals,
//!   dropdown overlays).
//! - [`chrome`]: `40px` Global Top Bar (zero Aurora tabs, `32x32` square avatar)
//!   and `40px` Global Bottom Action Bar.
//! - [`home`]: 1:1 SteamOS Home Screen (`460:215` featured + `2:3` carousel,
//!   `GoToLibrary` tile, `52px` focused label, 3 lower tabs with `LB`/`RB`).
//! - [`main_menu`]: 1:1 SteamOS `240px` Left Main Menu between `40px` chrome bars.
//! - [`library`]: 1:1 SteamOS Library (`58px` 8-tab bar, `2:3` two-pass grid,
//!   `348px` right Slide-Over Filter Drawer, 2×2 Collections collage).
//! - [`detail`]: 1:1 SteamOS Game Detail (`406px` full-bleed hero, strictly 1
//!   action row, 4 lower tabs with `LB`/`RB`, Soundtrack-safe).
//! - [`game_menus`]: 1:1 SteamOS `⚙` Gear Context Menu & 11-tab 2-column
//!   Game Properties Modal (`PagedSettingsDialog`).

pub(crate) mod chrome;
pub(in crate::bigpicture) mod content_transition;
pub(crate) mod controller;
pub(crate) mod controller_overview_paint;
pub(crate) mod detail;
pub(in crate::bigpicture) mod compat_feedback;
mod detail_body_paint;
mod library_backplate_paint;
mod library_material_paint;
mod main_menu_row_paint;

// The same painter tests also run in the standalone headless crate.
#[cfg(test)]
fn install_main_menu_test_fonts(ctx: &egui::Context) {
    ui::install_fonts_for_theme(ctx, false, ui::WeightPreset::Balanced, None);
}

mod tab_band_paint;
mod footer_wash;
pub(crate) mod game_menus;
pub(crate) mod gap5_geometry;
pub(crate) mod gap5_picker;
pub(crate) mod gap14;
pub(crate) mod glyphs;
pub(crate) mod home;
pub(crate) mod library;
pub(crate) mod main_menu;
pub(crate) mod modal_backdrop_gl;
pub(crate) mod modal_backdrop_paint;
pub(crate) mod modals;
pub(crate) mod osk;
pub(crate) mod primitives;
pub(crate) mod qam;
pub(crate) mod settings_paint;

use super::paint;
use super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use ui::{icons, widgets as w};

/// Wide detail uses the available logical size, independent of monitor model or density.
pub(in crate::bigpicture) fn gap2_wide(view: egui::Rect, scale: f32) -> bool {
    primitives::rect_is_finite(view) && scale.is_finite() && scale > 0.0
        && view.width() >= 760.0*scale && view.height() >= 360.0*scale
        && view.width() >= view.height()
}

pub(in crate::bigpicture) fn gap2_settings_display(view: egui::Rect, scale: f32) -> bool {
    gap2_wide(view, scale)
}

/// Use the launch card when the active skin, accessibility settings and layout permit it.
pub(crate) fn gap17_launch_reference(bp: &mut super::BigPicture, ctx: &egui::Context, scale: f32) -> bool {
    if bp.in_game() || !bp.is_steam_skin() { return false; }
    let view = ctx.content_rect();
    let acc = bp.settings.ensure_accessibility_loaded();
    let live_contrast = ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    !live_contrast && !acc.high_contrast && acc.ui_text_scale_pct == 100
        && super::steam_skin_views::launch_preparation_fits(view,scale)
}


// SPDX-License-Identifier: MIT
// Voice model interface: Copyright (c) 2026 SteamInRust contributors.
// Adapted against SteamInRust at 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8;
// full MIT notice accompanies crates/voice (J0). All layout/routing below is Aurora.
use model::voice::{CallTarget, VoiceSessionScope};
use model::{GroupChatId, SteamId};

/// Navigation only. A route never calls, answers, joins, or grants microphone
/// permission. The V8 page owns explicit consent; J1 owns scoped commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceRoute {
    Friends(Option<SteamId>),
    Group(GroupChatId),
}

impl VoiceRoute {
    fn for_target(target: CallTarget) -> Self {
        match target {
            CallTarget::Friend(id) => Self::Friends(Some(id)),
            CallTarget::Room { group, .. } => Self::Group(group),
        }
    }
}

// Observational gate for the existing, pre-navigation ROOT capture owner.
// Reading the menu state cannot arm the microphone or synthesize pad input.
#[cfg(target_os = "linux")]
pub(crate) fn voice_root_ui_open(bp: &super::BigPicture, ctx: &egui::Context) -> bool {
    bp.active && !bp.in_game() && !bp.osk_open()
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.pin_modal_open()
        && !bp.cloud_conflict.is_open() && !bp.launch_dialog && !bp.activate_product.is_open()
        && bp.shortcut_picker.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.guide_chord_sheet
        && ctx.viewport_id() == egui::ViewportId::ROOT
        && !ctx.egui_wants_keyboard_input()
        && ctx.input(|i| i.modifiers == egui::Modifiers::NONE)
}

/// Current authenticated CM voice scope, not a cached roster or a numeric
/// SteamId cast. A new login of the same account must get a different epoch.
pub(in crate::bigpicture) fn voice_session(state: &client::State) -> Option<VoiceSessionScope> {
    if state.steam_id == 0 || state.account == "demo" || !state.online()
        || state.phase != client::state::Phase::LoggedIn
    {
        return None;
    }
    state.voice_session_scope.filter(|s| s.account == state.steam_id && s.epoch != 0)
}

fn scoped_voice_call(
    state: &client::State,
) -> Option<(&model::voice::Call, model::voice::VoiceCallScope)> {
    let session = voice_session(state)?;
    let call = state.voice.call.as_ref()?;
    let scope = state.voice_call_scope?;
    (scope.session == session && scope.generation != 0 && scope.target == call.target)
        .then_some((call, scope))
}

fn scoped_call_target(state: &client::State) -> Option<CallTarget> {
    scoped_voice_call(state).map(|(call, _)| call.target)
}

/// Iterate the same room identities exposed on the group voice page. A voice
/// row and a text row with the same ID are also ambiguous. Never turn an
/// ambiguous cached row into a link or an occupancy readout.
pub(in crate::bigpicture) fn unique_group_voice_channels(
    group: &model::ChatGroup,
) -> impl Iterator<Item = &model::ChatRoomChannel> {
    let mut seen = std::collections::HashSet::new();
    let mut ambiguous = std::collections::HashSet::new();
    for room in &group.rooms {
        if !seen.insert(room.id) {
            ambiguous.insert(room.id);
        }
    }
    group.voice_channels().filter(move |room| room.id != 0 && !ambiguous.contains(&room.id))
}

pub(in crate::bigpicture) fn voice_route_available(state: &client::State, route: VoiceRoute) -> bool {
    if voice_session(state).is_none() {
        return false;
    }
    // A current scoped call must allow reaching the leave/mute controls even
    // if the corresponding cached friend/group row was removed meanwhile.
    if scoped_call_target(state).is_some_and(|t| VoiceRoute::for_target(t) == route) {
        return true;
    }
    match route {
        VoiceRoute::Friends(None) => true,
        VoiceRoute::Friends(Some(id)) => id != 0 && id != state.steam_id
            && (state.friends.get(&id) == Some(&model::Relationship::Friend)
                || state.voice.incoming.contains(&id)),
        VoiceRoute::Group(id) => id != 0 && state.chat_groups.get(&id)
            .is_some_and(|group| group.id == id && unique_group_voice_channels(group).next().is_some()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct VoiceHeaderLink {
    pub route: VoiceRoute,
    pub incoming: bool,
}
impl VoiceHeaderLink {
    pub fn label(self) -> &'static str {
        if self.incoming && self.route == VoiceRoute::Friends(None) { i18n::t!("Incoming voice call") }
        else if self.incoming { i18n::t!("Voice chat") }
        else { i18n::t!("Voice call in progress") }
    }
}

/// A header badge testifies only to current session state, not roster membership.
pub(in crate::bigpicture) fn voice_header_link(state: &client::State) -> Option<VoiceHeaderLink> {
    voice_projection(state).header_link()
}

/// Both a scoped call and incoming requests can coexist. Keep the active
/// call immediately reachable from the header, and a second explicit route
/// to incoming controls (or back to the active call), without accepting
/// or leaving anything as a side effect of navigation.
pub(in crate::bigpicture) fn voice_companion_route(state: &client::State, current: VoiceRoute)
    -> Option<(VoiceRoute, &'static str)>
{
    let link = voice_header_link(state)?;
    let actual = scoped_call_target(state).map(VoiceRoute::for_target)?;
    if !link.incoming { return None; }
    if current == actual {
        Some((VoiceRoute::Friends(None), i18n::t!("Incoming voice call")))
    } else if current == VoiceRoute::Friends(None) {
        Some((actual, i18n::t!("Voice call in progress")))
    } else { None }
}

/// The count is display-only; never synthesize a 64-bit participant ID or
/// interpret the 32-bit wire value as an SSRC. Deduplicate repeated memberships.
pub(in crate::bigpicture) fn voice_room_member_count(group: &model::ChatGroup) -> usize {
    unique_group_voice_channels(group).flat_map(|room| room.members_in_voice.iter().copied())
        .filter(|id| *id != 0).collect::<std::collections::HashSet<u32>>().len()
}

// One projection for the launcher header, native game layer and transient
// notices. Incoming is independent from an actually scoped call generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceNoticeKey {
    // Aggregate incoming identity belongs to the header/navigation only.
    Incoming(VoiceSessionScope),
    // A transient notice belongs to exactly one actor-issued invitation.
    IncomingTicket(model::voice::VoiceInviteTicket),
    Call(model::voice::VoiceCallScope, model::voice::CallPhase, bool),
}

impl VoiceNoticeKey {
    pub(crate) fn label(self) -> &'static str {
        use model::voice::CallPhase;
        match self {
            Self::Incoming(_) | Self::IncomingTicket(_) => "Incoming voice call",
            Self::Call(_, CallPhase::Connecting, _) => "Connecting voice",
            Self::Call(_, CallPhase::Ringing, _) => "Ringing",
            Self::Call(_, CallPhase::Reconnecting, _) => "Reconnecting voice (listen only)",
            Self::Call(_, CallPhase::InCall, true) => "In call (muted)",
            Self::Call(_, CallPhase::InCall, false) => "In voice call",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct VoiceProjection {
    pub incoming: Option<VoiceNoticeKey>,
    pub call: Option<VoiceNoticeKey>,
}

impl VoiceProjection {
    #[cfg(test)]
    pub(crate) fn contains(self, key: VoiceNoticeKey) -> bool {
        self.incoming == Some(key) || self.call == Some(key)
    }

    pub(crate) fn label(self) -> Option<String> {
        match (self.call, self.incoming) {
            (Some(c), Some(i)) => Some(format!("{} · {}", i18n::tr_dyn(c.label()), i18n::tr_dyn(i.label()))),
            (Some(k), None) | (None, Some(k)) => Some(i18n::tr_dyn(k.label())),
            (None, None) => None,
        }
    }

    pub(in crate::bigpicture) fn header_link(self) -> Option<VoiceHeaderLink> {
        let incoming = self.incoming.is_some();
        if let Some(VoiceNoticeKey::Call(scope, ..)) = self.call {
            return Some(VoiceHeaderLink { route: VoiceRoute::for_target(scope.target), incoming });
        }
        incoming.then_some(VoiceHeaderLink { route: VoiceRoute::Friends(None), incoming: true })
    }
}

// The reducer's bare peer list is compatibility display data. Recheck the
// actionable ticket scope and the current relationship, because the roster
// may have changed after the most recent voice update was published.
fn current_incoming_voice_tickets(
    state: &client::State,
    session: VoiceSessionScope,
) -> impl Iterator<Item = model::voice::VoiceInviteTicket> + '_ {
    state.voice.incoming_tickets.iter().copied().filter(move |ticket| {
        ticket.identifies(session)
            && state.friends.get(&ticket.peer) == Some(&model::Relationship::Friend)
    })
}

pub(crate) fn voice_projection(state: &client::State) -> VoiceProjection {
    let Some(session) = voice_session(state) else { return VoiceProjection::default(); };
    let incoming = current_incoming_voice_tickets(state, session).next()
        .map(|_| VoiceNoticeKey::Incoming(session));
    let call = scoped_call_notice(state);
    VoiceProjection { incoming, call }
}

fn scoped_call_notice(state: &client::State) -> Option<VoiceNoticeKey> {
    scoped_voice_call(state).map(|(call, scope)| {
        VoiceNoticeKey::Call(scope, call.phase, call.muted || call.mic_problem.is_some())
    })
}

/// The passive header stays a Copy, session-keyed projection. The FIFO
/// toast owner alone snapshots all admitted tickets, so a second invitation
/// never replaces the header or coalesces with one already ringing.
#[derive(Default)]
pub(crate) struct VoiceToastProjection {
    session: Option<VoiceSessionScope>,
    incoming_tickets: Vec<model::voice::VoiceInviteTicket>,
    call: Option<VoiceNoticeKey>,
}
impl VoiceToastProjection {
    pub(crate) fn contains(&self, key: VoiceNoticeKey) -> bool {
        match key {
            VoiceNoticeKey::IncomingTicket(ticket) => self.incoming_tickets.contains(&ticket),
            VoiceNoticeKey::Call(..) => self.call == Some(key),
            // A mere session badge is not a live individual toast.
            VoiceNoticeKey::Incoming(_) => false,
        }
    }

    pub(crate) fn new_since<'a>(&'a self, before: &'a Self)
        -> impl Iterator<Item = VoiceNoticeKey> + 'a
    {
        let same_session = self.session.is_some() && self.session == before.session;
        self.incoming_tickets.iter().copied().map(VoiceNoticeKey::IncomingTicket)
            .chain(self.call)
            .filter(move |key| same_session && !before.contains(*key))
    }
}

pub(crate) fn voice_toast_projection(state: &client::State) -> VoiceToastProjection {
    let Some(session) = voice_session(state) else { return VoiceToastProjection::default(); };
    // Preserve producer order, deduplicating full ticket identity (never
    // peer, display string or aggregate session). No bare roster peer can
    // enter this set; current relationship and exact scope are rechecked.
    let mut seen = std::collections::HashSet::new();
    let incoming_tickets = current_incoming_voice_tickets(state, session)
        .filter(|ticket| seen.insert(*ticket)).collect();
    VoiceToastProjection { session: Some(session), incoming_tickets, call: scoped_call_notice(state) }
}

#[cfg(test)]
#[test]
fn w15_voice_projection_keeps_current_call_and_incoming_separate() {
    use model::voice::{VoiceSessionScope,VoiceCallScope,CallTarget,CallPhase};
    let s=VoiceSessionScope{account:7,epoch:8};
    let c=VoiceCallScope{session:s,generation:9,target:CallTarget::Friend(10)};
    let key=VoiceNoticeKey::Call(c,CallPhase::Reconnecting,true);
    let projection=VoiceProjection {incoming:Some(VoiceNoticeKey::Incoming(s)),call:Some(key)};
    assert!(projection.contains(key));
    assert!(projection.contains(VoiceNoticeKey::Incoming(s)));
    assert!(!projection.contains(VoiceNoticeKey::Call(c,CallPhase::InCall,false)));
    assert!(!projection.contains(VoiceNoticeKey::Incoming(VoiceSessionScope{account:7,epoch:11})));
}

// The standalone painter has no desktop input router. This test exercises the
// real desktop Focus::item on the same frames that paint the shared rail.
#[cfg(test)]
mod library_rail_focus_tests {
    use super::glyphs::SteamGlyph;
    use super::library_backplate_paint::{
        RailTab, RecentRailCategory, library_rail_test_context, paint_library_rail,
    };
    use crate::bigpicture::{focus::{Dir, Focus, Place}, paint::GlyphFamily};
    use egui::{Color32, Pos2, Rect, pos2, vec2};

    #[test]
    fn m44a_library_rail_paints_only_final_focus_after_pointer_release() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let tabs = [
            RailTab { category: RecentRailCategory::Installed, label: "Installed", count: Some(7) },
            RailTab { category: RecentRailCategory::Favorites, label: "Favorites", count: Some(3) },
        ];
        let ids = [egui::Id::new("m44a-installed"), egui::Id::new("m44a-favorites")];

        for (clip, reduced_motion) in [
            (screen, false),
            (Rect::from_min_max(pos2(530.0, 40.0), pos2(735.0, 98.0)), true),
        ] {
            for destination in [1, 0] {
                let ctx = library_rail_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                focus.current = Some(ids[destination]);
                let mut time = 0.0;
                let mut frame = |events: Vec<egui::Event>, dir| {
                    time += 0.02;
                    let mut registrations = Vec::new();
                    let mut activations = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), events,
                        ..Default::default()
                    }, |ui| {
                        focus.begin(ui, dir, false);
                        paint_library_rail(
                            &ui.painter().with_clip_rect(clip), Pos2::ZERO, 1.0, &tabs, 0,
                            0, GlyphFamily::SteamDeck, [SteamGlyph::Lb, SteamGlyph::Rb],
                            (!reduced_motion).then_some(egui::Id::new("m44a-live-rail")), false,
                            |idx, hit, rail_clip| {
                                let response = focus.item(ui, ids[idx], hit, rail_clip, Place::Page);
                                registrations.push((idx, hit, rail_clip));
                                if response.activated {
                                    activations.push(idx);
                                }
                                response.focused
                            },
                        );
                    });
                    textures.finish(&mut out);
                    let boards = |fill| out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Rect(r) if r.fill == fill && r.rect.height() == 34.0 => Some(r.rect.center()),
                        _ => None,
                    }).collect::<Vec<_>>();
                    (registrations, activations, boards(Color32::WHITE),
                        boards(Color32::from_white_alpha(38)), focus.current)
                };

                let (geometry, _, _, _, _) = frame(vec![], None);
                assert_eq!(geometry.iter().map(|(idx, _, _)| *idx).collect::<Vec<_>>(), [0, 1]);
                let point = geometry[destination].1.intersect(geometry[destination].2).center();
                let direction = if destination == 1 { Dir::Left } else { Dir::Right };
                // Park the pointer at the target while the controller owns the opposite label.
                let (_, _, before, _, focused) = frame(vec![egui::Event::PointerMoved(point)], Some(direction));
                assert_eq!(focused, Some(ids[1 - destination]));
                assert_eq!(before, [geometry[1 - destination].1.center()]);
                let button = |pressed| egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                let (_, down, _, _, _) = frame(vec![button(true)], None);
                assert!(down.is_empty());
                let (registered, acted, white, gray, final_focus) = frame(vec![button(false)], None);
                assert_eq!(registered, geometry, "one registration per unchanged hit");
                assert_eq!(acted, [destination]);
                assert_eq!(final_focus, Some(ids[destination]));
                assert_eq!(white, [geometry[destination].1.center()]);
                if destination == 1 {
                    assert_eq!(gray, [geometry[0].1.center()], "logical selection stays gray");
                } else {
                    assert!(gray.is_empty());
                }
                let (idle, replay, white, _, _) = frame(vec![], None);
                assert_eq!(idle, geometry);
                assert!(replay.is_empty());
                assert_eq!(white, [geometry[destination].1.center()]);
            }
        }
    }
}

#[cfg(test)]
mod w08_voice_route_tests {
    use super::*;
    use model::voice::{Call, CallPhase, VoiceCallScope};

    fn state() -> client::State {
        let mut s = client::State::default();
        s.steam_id = model::account_to_steam_id(1);
        s.phase = client::state::Phase::LoggedIn;
        s.link = client::Link::Online;
        s.voice_session_scope = Some(VoiceSessionScope { account: s.steam_id, epoch: 7 });
        s
    }

    fn incoming_ticket(
        s: &mut client::State,
        peer: SteamId,
        generation: u64,
    ) -> model::voice::VoiceInviteTicket {
        s.friends.insert(peer, model::Relationship::Friend);
        model::voice::VoiceInviteTicket {
            session: s.voice_session_scope.unwrap(),
            peer,
            voice_chat: 100 + generation,
            generation,
        }
    }

    #[test]
    fn w08_voice_header_uses_actual_call_and_scope_not_roster() {
        let mut s = state();
        let target = CallTarget::Friend(model::account_to_steam_id(2));
        assert!(voice_header_link(&s).is_none());
        s.voice.call = Some(Call { target, phase: CallPhase::Ringing, people: vec![],
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        assert!(voice_header_link(&s).is_none());
        s.voice_call_scope = Some(VoiceCallScope { session: s.voice_session_scope.unwrap(),
            generation: 3, target });
        assert_eq!(voice_header_link(&s), Some(VoiceHeaderLink {
            route: VoiceRoute::Friends(Some(model::account_to_steam_id(2))), incoming: false }));
        let peer = model::account_to_steam_id(3);
        s.voice.incoming = vec![peer];
        assert!(!voice_header_link(&s).unwrap().incoming, "a display peer is not a ticket");
        let ticket = incoming_ticket(&mut s, peer, 1);
        s.voice.incoming_tickets = vec![ticket];
        let active = VoiceRoute::Friends(Some(model::account_to_steam_id(2)));
        assert_eq!(voice_header_link(&s), Some(VoiceHeaderLink { route: active, incoming: true }));
        assert_eq!(voice_companion_route(&s, active).map(|v| v.0), Some(VoiceRoute::Friends(None)));
        assert_eq!(voice_companion_route(&s, VoiceRoute::Friends(None)).map(|v| v.0), Some(active));
        s.voice.incoming.clear();
        // Leave the old ticket in the snapshot to check epoch retirement.
        s.voice_session_scope.as_mut().unwrap().epoch += 1;
        assert!(voice_header_link(&s).is_none());
        assert!(!voice_route_available(&s, VoiceRoute::Friends(Some(model::account_to_steam_id(2)))));
    }

    #[test]
    fn w08_voice_incoming_and_group_route_require_current_owner() {
        let mut s = state();
        let peer = model::account_to_steam_id(4);
        s.voice.incoming = vec![0, s.steam_id, peer];
        assert!(voice_projection(&s).label().is_none());
        let ticket = incoming_ticket(&mut s, peer, 1);
        s.voice.incoming_tickets = vec![ticket];
        assert_eq!(voice_header_link(&s), Some(VoiceHeaderLink {
            route: VoiceRoute::Friends(None), incoming: true }));
        assert!(!voice_route_available(&s, VoiceRoute::Group(20)));
        s.voice_session_scope.as_mut().unwrap().account = model::account_to_steam_id(9);
        assert!(voice_header_link(&s).is_none());
        assert!(!voice_route_available(&s, VoiceRoute::Friends(None)));
    }

    #[test]
    fn w52_voice_badge_requires_live_authenticated_friend_tickets() {
        let mut s = state();
        let a = incoming_ticket(&mut s, model::account_to_steam_id(3), 1);
        let b = incoming_ticket(&mut s, model::account_to_steam_id(4), 2);
        let invalid = [
            model::voice::VoiceInviteTicket { session: VoiceSessionScope { epoch: 6, ..a.session }, ..a },
            model::voice::VoiceInviteTicket { session: VoiceSessionScope { account: b.peer, ..a.session }, ..a },
            model::voice::VoiceInviteTicket { voice_chat: 0, ..a },
            model::voice::VoiceInviteTicket { generation: 0, ..a },
            model::voice::VoiceInviteTicket { peer: 0, ..a },
            model::voice::VoiceInviteTicket { peer: a.session.account, ..a },
            model::voice::VoiceInviteTicket { peer: model::account_to_steam_id(5), ..a },
        ];
        s.voice.incoming = vec![a.peer, b.peer];
        s.voice.incoming_tickets = invalid.to_vec();
        assert!(voice_projection(&s).label().is_none());
        assert!(voice_header_link(&s).is_none());

        // Genuine tickets alone are enough; compatibility lists may lag them.
        s.voice.incoming.clear();
        s.voice.incoming_tickets.extend([a, b, a]);
        let key = VoiceNoticeKey::Incoming(a.session);
        let before = voice_projection(&s);
        assert!(before.contains(key));
        assert_eq!(before.label(), Some(i18n::tr_dyn("Incoming voice call")));
        assert_eq!(before.header_link(), Some(VoiceHeaderLink {
            route: VoiceRoute::Friends(None), incoming: true }));
        s.voice.incoming_tickets.reverse();
        s.voice.incoming_tickets.retain(|ticket| *ticket != a);
        assert!(voice_projection(&s).contains(key), "B stays visible without replaying the session key");

        s.friends.remove(&b.peer);
        s.voice.incoming = vec![a.peer, b.peer];
        assert!(!voice_projection(&s).contains(key), "removing a friend retires the toast before voice republishes");
        s.friends.insert(b.peer, model::Relationship::Friend);
        s.voice.incoming_tickets.retain(|ticket| *ticket != b);
        assert!(voice_header_link(&s).is_none(), "removing the final ticket retires the badge");

        s.voice.incoming_tickets.push(b);
        assert!(voice_projection(&s).contains(key));
        s.link = client::Link::Reconnecting { attempt: 1, retry_in: 1 };
        assert!(voice_projection(&s).label().is_none());
        assert!(voice_header_link(&s).is_none());
        s.link = client::Link::Online;
        s.voice_session_scope.as_mut().unwrap().epoch += 1;
        assert!(!voice_projection(&s).contains(key), "the old ticket cannot survive a relogin");

        s.steam_id = model::account_to_steam_id(9);
        s.voice_session_scope.as_mut().unwrap().account = s.steam_id;
        assert!(voice_projection(&s).label().is_none());
        assert!(voice_header_link(&s).is_none());
    }

    #[test]
    fn w52_voice_notice_snapshot_keeps_all_current_tickets_and_call_independent() {
        let mut s=state();
        let a=incoming_ticket(&mut s,model::account_to_steam_id(3),1);
        let b=incoming_ticket(&mut s,model::account_to_steam_id(4),2);
        let before=voice_toast_projection(&s);
        s.voice.incoming_tickets=vec![b,a,b];
        let after=voice_toast_projection(&s);
        let key=VoiceNoticeKey::IncomingTicket;
        assert_eq!(after.new_since(&before).collect::<Vec<_>>(),[key(b),key(a)],
            "the same accepted snapshot may introduce two distinct invitations");
        assert!(!after.contains(VoiceNoticeKey::Incoming(a.session)),
            "only the header is a session-level incoming badge");
        assert_eq!(voice_projection(&s).incoming,Some(VoiceNoticeKey::Incoming(a.session)));

        let target=CallTarget::Friend(model::account_to_steam_id(2));
        s.voice.call=Some(Call { target,phase:CallPhase::Ringing,people:vec![],
            muted:true,deaf:false,mic_problem:None,speaker_problem:None });
        let call=VoiceCallScope {session:a.session,generation:81,target};
        s.voice_call_scope=Some(call);
        let active=voice_toast_projection(&s);
        let call_key=VoiceNoticeKey::Call(call,CallPhase::Ringing,true);
        assert_eq!(active.new_since(&after).collect::<Vec<_>>(),[call_key]);
        assert!(active.contains(key(a)) && active.contains(key(b)) && active.contains(call_key));
        s.voice.incoming_tickets.retain(|ticket|*ticket!=b);
        let revoked=voice_toast_projection(&s);
        assert!(!revoked.contains(key(b)) && revoked.contains(key(a)) && revoked.contains(call_key));
        assert!(revoked.new_since(&active).next().is_none());

        // A populated new session is not a same-login FIFO difference.
        let next=VoiceSessionScope {epoch:a.session.epoch+1,..a.session};
        s.voice_session_scope=Some(next);
        let next_a=model::voice::VoiceInviteTicket {session:next,..a};
        s.voice.incoming_tickets=vec![next_a];
        let next_snapshot=voice_toast_projection(&s);
        assert!(next_snapshot.contains(key(next_a)));
        assert!(!next_snapshot.contains(key(a)) && !next_snapshot.contains(call_key));
        assert!(next_snapshot.new_since(&revoked).next().is_none());
    }

    #[test]
    fn w08_voice_group_counts_only_voice_account_members() {
        let g = model::ChatGroup { id: 20, rooms: vec![
            model::ChatRoomChannel { id: 1, voice_allowed: false, members_in_voice: vec![9], ..Default::default() },
            model::ChatRoomChannel { id: 2, voice_allowed: true, members_in_voice: vec![0, 2, 2, 3], ..Default::default() },
            model::ChatRoomChannel { id: 3, voice_allowed: true, members_in_voice: vec![3, 4], ..Default::default() },
        ], ..Default::default() };
        assert_eq!(voice_room_member_count(&g), 3);
        let mut s = state();
        s.chat_groups.insert(g.id, g);
        assert!(voice_route_available(&s, VoiceRoute::Group(20)));
    }

    #[test]
    fn w52_voice_group_route_requires_unique_allowed_room_or_exact_live_call() {
        let mut s = state();
        let room = |id, voice_allowed, members_in_voice| model::ChatRoomChannel {
            id, voice_allowed, members_in_voice, ..Default::default()
        };
        let group = model::ChatGroup { id: 20, rooms: vec![
            room(0, true, vec![21]), room(1, true, vec![22]), room(1, false, vec![]),
            room(2, true, vec![23]), room(2, true, vec![24]), room(3, false, vec![25]),
        ], ..Default::default() };
        assert_eq!(voice_room_member_count(&group), 0);
        s.chat_groups.insert(group.id, group);
        let route = VoiceRoute::Group(20);
        assert!(!voice_route_available(&s, route));

        let group = s.chat_groups.get_mut(&20).unwrap();
        group.rooms.push(room(4, true, vec![8, 8, 9]));
        assert_eq!(voice_room_member_count(group), 2);
        assert!(voice_route_available(&s, route));
        let group = s.chat_groups.get_mut(&20).unwrap();
        group.id = 21;
        assert!(!voice_route_available(&s, route));

        s.chat_groups.remove(&20);
        let target = CallTarget::Room { group: 20, room: 1 };
        let session = s.voice_session_scope.unwrap();
        s.voice.call = Some(Call { target, phase: CallPhase::InCall, people: vec![],
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        assert!(!voice_route_available(&s, route), "an unscoped call cannot reopen a removed roster");
        s.voice_call_scope = Some(VoiceCallScope { session, target, generation: 9 });
        assert!(voice_route_available(&s, route), "the exact active call keeps its safety controls");
        assert!(!voice_route_available(&s, VoiceRoute::Group(21)));
        s.voice_session_scope.as_mut().unwrap().epoch += 1;
        assert!(!voice_route_available(&s, route), "a stale call cannot reopen the route");
    }

    #[test]
    fn w15_voice_projection_rejects_stale_or_unscoped_entries() {
        let mut s = state();
        let target = CallTarget::Friend(model::account_to_steam_id(2));
        s.voice.call = Some(Call { target, phase: CallPhase::InCall, people: vec![],
            muted: false, deaf: false, mic_problem: None, speaker_problem: None });
        s.voice.incoming = vec![0, s.steam_id];
        let session = s.voice_session_scope.unwrap();
        let mut scope = VoiceCallScope { session, generation: 0, target };
        s.voice_call_scope = Some(scope);
        assert!(voice_projection(&s).label().is_none());
        assert!(voice_header_link(&s).is_none());

        scope.generation = 3;
        scope.target = CallTarget::Friend(model::account_to_steam_id(4));
        s.voice_call_scope = Some(scope);
        assert!(voice_projection(&s).call.is_none());

        scope.target = target;
        s.voice_call_scope = Some(scope);
        let peer = model::account_to_steam_id(5);
        s.voice.incoming.push(peer);
        assert!(voice_projection(&s).incoming.is_none());
        let ticket = incoming_ticket(&mut s, peer, 1);
        s.voice.incoming_tickets = vec![ticket];
        let projection = voice_projection(&s);
        assert!(projection.contains(VoiceNoticeKey::Call(scope, CallPhase::InCall, false)));
        assert!(projection.contains(VoiceNoticeKey::Incoming(session)));
        assert_eq!(projection.header_link(), voice_header_link(&s));

        s.voice_session_scope.as_mut().unwrap().epoch = 0;
        assert!(voice_projection(&s).label().is_none());
        assert!(voice_header_link(&s).is_none());
    }
}


// These tests require the live application host. Shared painter tests keep the
// standalone crate independent via a separate test-only font hook and actual
// headless painter/interaction assertions.
#[cfg(test)]
pub(crate) fn install_controller_test_fonts(ctx: &egui::Context) {
    ui::install_fonts(ctx);
}

#[cfg(test)]
mod m50f_controller_host_tests {
    use crate::test_textures::FrameTextures;
    use egui::{Rect, pos2, vec2};

    #[test]
    fn w53_overview_localized_rear_grid_owns_binding_and_gear_after_bank_change() {
        use super::controller::{
            ActionSetPill, ControllerInputPreference, ControllerOverviewAction as Action,
            ControllerOverviewModel, ControllerQuickSummary, PaddleSource, RearBindingOrigin,
            draw_controller_overview_mode, overview_action_set_id, overview_paddle_id,
        };
        use crate::bigpicture::focus::Focus;
        use crate::test_textures::last_pass_widget;
        use egui::{Event, Id, Modifiers, PointerButton};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 1280.0));
        let bank_ids = [Id::new("synthetic-safe-bank-a"), Id::new("synthetic-safe-bank-b")];
        let rear_proof = Id::new("synthetic-rear-layout-witness");
        let short = ["上一页", "下一页", "主菜单", "取消"];
        let long = [
            "长按左背键切换至下一组操作并保留当前游戏的显示设置",
            "长按右背键显示上一页操作说明并保持布局预览开启",
            "长按左下背键显示控制器快捷指令及完整按键名称",
            "长按右下背键返回上一组并恢复原来的操作提示",
        ];
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut rear_rows = Vec::new();
        let mut time = 1.0;
        let mut frame = |model: &ControllerOverviewModel<'_>, confirm: Option<Id>, events: Vec<Event>| {
            time += 0.1;
            let mut intents = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(time), events, ..Default::default()
            }, |ui| {
                if let Some(id) = confirm {
                    focus.current = Some(id);
                }
                focus.begin(ui, None, confirm.is_some());
                let (_, intent, _) = draw_controller_overview_mode(ui, &mut focus, screen, 0.0, 1.5, model, None);
                intents.extend(intent);
            });
            textures.finish(&mut output);
            (output, intents)
        };
        let pointer = |pos, pressed| vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ];
        let center = |id| {
            let widget = last_pass_widget(&ctx, id).expect("registered visible control");
            assert!(widget.enabled);
            assert_eq!(widget.interact_rect, widget.rect, "complete hit target");
            assert!(screen.contains_rect(widget.interact_rect));
            widget.interact_rect.center()
        };
        let mut selected_by_click = None;
        let mut retired_bank_contact = None;

        for (active, select, labels) in [(0, 1, short), (1, 0, long), (0, 1, short)] {
            let model = ControllerOverviewModel {
                app_id: 42, game_title: "Synthetic layout",
                steam_input_preference: ControllerInputPreference::Enabled,
                virtual_target_label: None, virtual_face_label: None,
                virtual_target_hint: None, device_preset_label: None, observed: None,
                layout_name: "Fixture", can_edit: true, can_view: true,
                can_open_input: false, can_open_calibration: false, rumble_enabled: false,
                quick: Some(ControllerQuickSummary {
                    extended_buttons_enabled: true, rear_origin: RearBindingOrigin::EndpointProven,
                    rear_scope_proof: Some(rear_proof), rear_input_missing: false,
                    rear_bindings: labels.map(str::to_owned),
                    r5_subcommand: None, r5_sub_proof: None, action_set_reason: None,
                    gyro_mode: "Off".into(), gyro_note: None, gyro_proof: None,
                    odin_test: None, odin_overview: None, saved_layout: None, axes: None,
                    action_sets: ["默认", "长按时使用另外一套快捷指令和显示提示"]
                        .into_iter().zip(bank_ids)
                        .map(|(label, proof)| ActionSetPill { proof: Some(proof), label: label.into() })
                        .collect(),
                    active_action_set: Some(active),
                }),
            };
            if let Some(selected) = selected_by_click {
                assert_eq!(bank_ids[active], selected, "paint the bank selected on the previous projection");
            }
            let select_id = overview_action_set_id(model.app_id, Some(bank_ids[select]));
            let expected_select = Action::SelectActionSet(Some(bank_ids[select]));
            // No previous witness for this projection, even if its focus ID
            // was registered under the previous bank. Do not accept stale A.
            assert!(frame(&model, Some(select_id), vec![]).1.is_empty(),
                "bank {active}: A must not reuse an unpainted or previous-bank witness");
            let retired = retired_bank_contact.take();
            if let Some((_, old_center)) = retired {
                // Release the outgoing-bank pointer without a fresh down in
                // this bank. Held-input paint need not expose live widgets.
                assert!(frame(&model, None, pointer(old_center, false)).1.is_empty(),
                    "bank {active}: an old-bank pointer up must not select");
            }
            assert!(frame(&model, None, vec![]).1.is_empty());
            if let Some((id, old_center)) = retired {
                assert_eq!(center(id), old_center, "the rebank kept the same hit target");
            }
            let (output, actual_intents) = frame(&model, Some(select_id), vec![]);
            assert_eq!(actual_intents, [expected_select]);
            let targets: Vec<_> = (0..4).flat_map(|slot| [false, true].map(|gear| {
                let id = overview_paddle_id(model.app_id, slot, gear);
                let widget = last_pass_widget(&ctx, id).expect("real binding and gear response");
                assert!(screen.contains_rect(widget.rect));
                assert!(widget.interact_rect.width() >= 43.99 && widget.interact_rect.height() >= 43.99);
                widget.rect
            })).collect();
            for (i, rect) in targets.iter().enumerate() {
                assert!(targets[i + 1..].iter().all(|other| !rect.intersects(*other)));
            }
            assert_eq!(targets[0].top(), targets[2].top());
            assert_eq!(targets[4].top(), targets[6].top());
            assert!(targets[0].bottom() < targets[4].top());
            for (slot, label) in labels.into_iter().enumerate() {
                let binding = targets[2 * slot];
                let gear = targets[2 * slot + 1];
                assert!(binding.right() < gear.left());
                let count_text = output.shapes.iter().filter(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.text() == label && !t.galley.elided
                        && binding.expand(0.05).contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                        && shape.clip_rect.expand(0.05).contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                )).count();
                assert_eq!(count_text, 1, "unclipped binding text for slot {slot}");
                assert_eq!(output.shapes.iter().filter(|shape| matches!(&shape.shape,
                    egui::Shape::Mesh(m) if m.vertices.len() == 64 && m.indices.len() == 192
                        && m.vertices.iter().all(|v| gear.contains(v.pos)))).count(), 1);
            }
            let a_binding = center(overview_paddle_id(model.app_id, 0, false));
            let a_gear = center(overview_paddle_id(model.app_id, 0, true));
            assert!(frame(&model, None, pointer(a_binding, true)).1.is_empty());
            assert!(frame(&model, None, pointer(a_gear, false)).1.is_empty(),
                "a binding down cannot open the adjacent gear");

            for slot in 0..4 {
                for (gear, source) in [(false, PaddleSource::Binding), (true, PaddleSource::Gear)] {
                    let target = center(overview_paddle_id(model.app_id, slot, gear));
                    assert!(frame(&model, None, pointer(target, true)).1.is_empty());
                    assert_eq!(frame(&model, None, pointer(target, false)).1,
                        [Action::OpenPaddle(slot, source)], "bank {active}, rear slot {slot}, gear {gear}");
                }
            }
            let bank_center = center(select_id);
            assert!(frame(&model, None, pointer(bank_center, true)).1.is_empty());
            let (_, physical_intents) = frame(&model, None, pointer(bank_center, false));
            assert_eq!(physical_intents, [expected_select]);
            let [Action::SelectActionSet(Some(selected))] = physical_intents.as_slice() else {
                unreachable!("the physical click emitted the exact next bank");
            };
            selected_by_click = Some(*selected);
            if rear_rows.len() == 1 {
                // Cover both a clean rebank and another rebank with an old
                // contact on a pill whose hit target keeps the same geometry.
                assert!(frame(&model, None, pointer(bank_center, true)).1.is_empty());
                retired_bank_contact = Some((select_id, bank_center));
            }
            rear_rows.push(targets);
        }
        assert!(rear_rows[1][0].height() > rear_rows[0][0].height());
        assert_eq!(rear_rows[0], rear_rows[2]);
    }

}


#[cfg(test)]
mod m50f_osk_host_tests {
    use crate::bigpicture::osk::{OskState, delete_after_caret, delete_before_caret};

    #[test]
    fn m48s_scrolled_han_reading_mark_native_deletion_is_atomic_next_to_emoji() {
        let prefix = "Long search draft, ".repeat(12);
        let start = prefix.chars().count();
        let end = start + 2;
        let suffix = "\u{1f469}\u{200d}\u{1f4bb}\u{6587}Z";
        for mark in ['\u{16ff0}', '\u{16ff1}'] {
            let query = format!("{prefix}\u{5c71}{mark}{suffix}");
            for backwards in [true, false] {
                let mut editor = OskState::default();
                let mut edited = query.clone();
                editor.caret = if backwards { end } else { start };
                assert!(if backwards {
                    delete_before_caret(&mut editor, &mut edited, false)
                } else {
                    delete_after_caret(&mut editor, &mut edited)
                });
                assert_eq!(edited, format!("{prefix}{suffix}"));
                assert_eq!(editor.caret, start);
            }
        }
    }
}

// This fixture exercises the native presentation resolver and actual input
// observation, which the standalone render-only crate deliberately lacks.
#[cfg(test)]
mod m50l_live_hint_host_tests {
    use crate::bigpicture::input::{ButtonHintMode, Device, Press};
    use crate::bigpicture::paint::GlyphFamily;
    use super::glyphs::{
        GlyphStyle, HintInputContext, PromptPresentation, effective_steam_pad_mode_for_input,
        measure_prompt_item, paint_prompt_item,
    };
    use egui::{Rect, Shape, pos2};

    #[test]
    fn live_family_switch_repaints_the_same_back_prompt_without_stale_keycap() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let keyboard = HintInputContext::observe(&[egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            modifiers: egui::Modifiers::NONE,
            pressed: true,
            repeat: false,
        }], |k| k == egui::Key::Escape).expect("physical Back key");
        let mouse = HintInputContext::observe(&[egui::Event::PointerButton {
            pos: pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
            pressed: true,
        }], |_| false).expect("real pointer down presentation");
        assert_eq!(mouse, HintInputContext::Mouse);
        let label = "Zurück";
        for (pads, device, last, live, expected_family, expected_ink) in [
            (1, Device::Pad, HintInputContext::Pad, Some(GlyphFamily::Xbox), GlyphFamily::Xbox, "B"),
            (1, Device::Keyboard, keyboard, Some(GlyphFamily::Xbox), GlyphFamily::Keyboard, "Esc"),
            (1, Device::Keyboard, mouse, Some(GlyphFamily::Xbox), GlyphFamily::Keyboard, "Esc"),
            (0, Device::Keyboard, HintInputContext::Neutral, None, GlyphFamily::Keyboard, "Esc"),
            (1, Device::Pad, HintInputContext::Pad, Some(GlyphFamily::Nintendo), GlyphFamily::Nintendo, "A"),
        ] {
            let mode = effective_steam_pad_mode_for_input(ButtonHintMode::Auto, false, pads, device, false, last);
            let presentation = PromptPresentation::capture(mode, true, || (live, false));
            assert_eq!(presentation.family, expected_family);
            let mut occupied = Rect::NOTHING;
            let mut width = 0.0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let glyph = presentation.glyph(Press::B);
                width = measure_prompt_item(p, glyph, label, presentation.family, 1.5);
                occupied = paint_prompt_item(p, pos2(20.0, 50.0), glyph, label, presentation.family, GlyphStyle::FooterLight, 1.5);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!((width - occupied.width()).abs() < 0.01);
            let ink: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Text(t) if occupied.contains_rect(t.visual_bounding_rect()) =>
                    Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert_eq!(ink, [expected_ink, "ZURÜCK"], "repainted Back only");
        }
    }

    #[test]
    fn m49u_footer_repaints_on_touch_focus_and_fresh_pad_family() {
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let finger = pos2(82.0, 72.0);
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(4), id: TouchId(2), phase, pos: finger, force: None,
        };
        let pointer = |pressed| Event::PointerButton {
            pos: finger, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let key = |repeat| Event::Key {
            key: Key::Escape, physical_key: Some(Key::Escape), pressed: true,
            repeat, modifiers: Modifiers::NONE,
        };
        let mut last = HintInputContext::Pad;
        for (events, pad_edge, pads, live, swapped, action, label, expected_source, expected_ink) in [
            (vec![key(false)], false, 1, GlyphFamily::Xbox, false, Press::B, "Back", HintInputContext::Keyboard, "Esc"),
            (vec![touch(TouchPhase::Start), Event::PointerMoved(finger), pointer(true)], false, 1,
                GlyphFamily::Xbox, false, Press::A, "Select", HintInputContext::Touch, "A"),
            (vec![touch(TouchPhase::End), pointer(false), Event::PointerGone, key(true)], false, 1,
                GlyphFamily::Xbox, false, Press::B, "Back", HintInputContext::Touch, "B"),
            (vec![], true, 1, GlyphFamily::Nintendo, true, Press::B, "Back", HintInputContext::Pad, "B"),
            (vec![touch(TouchPhase::Start), Event::PointerMoved(finger), pointer(true)], false, 0,
                GlyphFamily::Nintendo, true, Press::B, "Close", HintInputContext::Touch, "Esc"),
        ] {
            let observed = HintInputContext::observe(&events, |k| k == Key::Escape);
            // The native input owner supplies the positively observed pad edge.
            if let Some(source) = observed.or(pad_edge.then_some(HintInputContext::Pad)) {
                last = source;
            }
            let device = if pad_edge { Device::Pad } else { Device::Keyboard };
            let pad_mode = effective_steam_pad_mode_for_input(ButtonHintMode::Auto, false, pads, device, false, last);
            let presentation = PromptPresentation::capture(pad_mode, true, || (Some(live), swapped));
            let mut occupied = Rect::NOTHING;
            let mut measured = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let p = ui.painter();
                let glyph = presentation.glyph(action);
                measured = measure_prompt_item(p, glyph, label, presentation.family, 1.42);
                occupied = paint_prompt_item(p, pos2(20.0, 50.0), glyph, label, presentation.family, GlyphStyle::FooterLight, 1.42);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(last, expected_source);
            assert!((measured - occupied.width()).abs() < 0.01);
            let ink: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Text(t) if occupied.contains_rect(t.visual_bounding_rect()) =>
                    Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert_eq!(ink, [expected_ink, label.to_ascii_uppercase().as_str()]);
        }
    }
}
