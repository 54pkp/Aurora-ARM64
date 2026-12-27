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
mod detail_body_paint;
mod library_backplate_paint;
mod library_material_paint;
mod main_menu_row_paint;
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

/// Current authenticated CM voice scope, not a cached roster or a numeric
/// SteamId cast. A new login of the same account must get a different epoch.
pub(in crate::bigpicture) fn voice_session(state: &client::State) -> Option<VoiceSessionScope> {
    if state.steam_id == 0 || !state.online() || state.phase != client::state::Phase::LoggedIn {
        return None;
    }
    state.voice_session_scope.filter(|s| s.account == state.steam_id)
}

fn scoped_call_target(state: &client::State) -> Option<CallTarget> {
    let session = voice_session(state)?;
    let call = state.voice.call.as_ref()?;
    let scope = state.voice_call_scope?;
    (scope.session == session && scope.target == call.target).then_some(call.target)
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
            .is_some_and(|g| g.id == id && g.voice_channels().any(|r| r.id != 0)),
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

/// A header badge testifies only to current session state. A roster's
/// members_in_voice entries are 32-bit account numbers, not live call scope
/// or SSRCs; neither stale memberships nor another user's presence imply a call.
pub(in crate::bigpicture) fn voice_header_link(state: &client::State) -> Option<VoiceHeaderLink> {
    voice_session(state)?;
    let incoming = state.voice.incoming.iter().any(|id| *id != 0 && *id != state.steam_id);
    if let Some(target) = scoped_call_target(state) {
        return Some(VoiceHeaderLink { route: VoiceRoute::for_target(target), incoming });
    }
    incoming.then_some(VoiceHeaderLink { route: VoiceRoute::Friends(None), incoming: true })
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
    group.voice_channels().flat_map(|room| room.members_in_voice.iter().copied())
        .filter(|id| *id != 0).collect::<std::collections::HashSet<u32>>().len()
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
        s.voice.incoming = vec![model::account_to_steam_id(3)];
        let active = VoiceRoute::Friends(Some(model::account_to_steam_id(2)));
        assert_eq!(voice_header_link(&s), Some(VoiceHeaderLink { route: active, incoming: true }));
        assert_eq!(voice_companion_route(&s, active).map(|v| v.0), Some(VoiceRoute::Friends(None)));
        assert_eq!(voice_companion_route(&s, VoiceRoute::Friends(None)).map(|v| v.0), Some(active));
        s.voice.incoming.clear();
        s.voice_session_scope.as_mut().unwrap().epoch += 1;
        assert!(voice_header_link(&s).is_none());
        assert!(!voice_route_available(&s, VoiceRoute::Friends(Some(model::account_to_steam_id(2)))));
    }

    #[test]
    fn w08_voice_incoming_and_group_route_require_current_owner() {
        let mut s = state();
        s.voice.incoming = vec![0, s.steam_id, model::account_to_steam_id(4)];
        assert_eq!(voice_header_link(&s), Some(VoiceHeaderLink {
            route: VoiceRoute::Friends(None), incoming: true }));
        assert!(!voice_route_available(&s, VoiceRoute::Group(20)));
        s.voice_session_scope.as_mut().unwrap().account = model::account_to_steam_id(9);
        assert!(voice_header_link(&s).is_none());
        assert!(!voice_route_available(&s, VoiceRoute::Friends(None)));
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
}
