//! One explicit screenshot request, bound to the last live ROOT authority.
//! Neither a renderer payload nor a compositor observation grants consent.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::bigpicture::system::recording::RecordingScope;
use super::{ManagedRenderScope, PerfOverlayLevel};

const ROOT_TTL: Duration = Duration::from_millis(750);
const REQUEST_TTL: Duration = Duration::from_secs(3);
const CAPTURE_TTL: Duration = Duration::from_secs(10);
pub(super) const ROOT_TICK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) owner: u64,
    pub(crate) login: u64,
    pub(crate) app: u32,
    pub(crate) revision: u64,
    pub(crate) login_generation: u64,
    pub(crate) game_instance: u64,
    pub(crate) include_ui: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    pub(super) identity: Identity,
    generation: u64,
    serial: u64,
    requested: Instant,
}

impl Ticket {
    /// The producer's checked nonzero serial, not the Vulkan generation or
    /// AppID. Never assign another serial when the renderer becomes ready.
    pub(super) fn request_id(self) -> u64 { self.serial }
}

/// Match the exact render offer observed after the current sync. Readiness of
/// the *public* protocol is still validated independently by Session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PublicProof {
    pub(super) scope: ManagedRenderScope,
    pub(super) foreground_lease: (u64, u32),
    pub(super) connection: u64,
    pub(super) chain: u64,
    pub(super) level: PerfOverlayLevel,
}

impl PublicProof {
    fn matches(self, id: Identity) -> bool {
        id.include_ui && id.owner != 0 && id.login != 0 && id.app != 0 && id.revision != 0
            && self.scope.owner == id.owner && self.scope.app_id == id.app
            && self.scope.playing_revision == id.revision && self.scope.output_generation != 0
            && self.scope.peer_pid != 0 && self.scope.peer_start_ticks != 0
            && self.foreground_lease.0 != 0 && self.foreground_lease.1 != 0
            && self.connection != 0 && self.chain != 0 && self.level.is_visible()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActivePath {
    Native,
    Public { proof: PublicProof, saving: bool, synced_at: Instant },
}

/// Opaque producer-bound physical pad edge. The consumer cannot construct or
/// retarget it; a failed queue send never creates a pending capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PadStamp(Ticket);

#[derive(Default)]
struct Route {
    generation: u64,
    serial: u64,
    admitted_serial: u64,
    current: Option<(Identity, Instant)>,
    pending: Option<Ticket>,
    active: Option<(Ticket, RecordingScope, Instant, ActivePath)>,
}

impl Route {
    fn revoke(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current = None;
        self.pending = None;
        self.active = None;
    }

    fn publish(&mut self, next: Option<Identity>, now: Instant) {
        if self.current.map(|(identity, _)| identity) != next
            || self.current.is_some_and(|(_, seen)| now.saturating_duration_since(seen) >= ROOT_TTL)
        {
            self.revoke();
        }
        self.current = next.map(|identity| (identity, now));
    }

    fn current_at(&self, now: Instant) -> Option<Identity> {
        self.current.filter(|(_, seen)| now.saturating_duration_since(*seen) < ROOT_TTL)
            .map(|(identity, _)| identity)
    }

    fn stamp(&mut self, now: Instant) -> Option<PadStamp> {
        let identity = self.current_at(now)?;
        self.serial = self.serial.checked_add(1)?;
        Some(PadStamp(Ticket { identity, generation: self.generation, serial: self.serial, requested: now }))
    }

    fn admit(&mut self, stamp: PadStamp, now: Instant) -> bool {
        let ticket = stamp.0;
        if ticket.generation != self.generation || self.current_at(now) != Some(ticket.identity)
            || now.checked_duration_since(ticket.requested).is_none_or(|age| age >= ROOT_TTL)
            || ticket.serial <= self.admitted_serial || ticket.serial > self.serial
        { return false; }
        // Consume even when busy. Replaying the original edge after the
        // earlier job finishes cannot produce another screenshot.
        self.admitted_serial = ticket.serial;
        if self.pending.is_some() || self.active.is_some() { return false; }
        self.pending = Some(ticket);
        true
    }

    fn request(&mut self, now: Instant) -> bool {
        self.stamp(now).is_some_and(|stamp| self.admit(stamp, now))
    }

    fn pending(&self, now: Instant) -> Option<Ticket> {
        self.pending.filter(|ticket| self.current_at(now) == Some(ticket.identity)
            && ticket.generation == self.generation
            && now.saturating_duration_since(ticket.requested) < REQUEST_TTL)
    }

    fn begin(&mut self, ticket: Ticket, scope: RecordingScope, now: Instant) -> bool {
        if ticket.identity.include_ui { return false; } // No silent native fallback.
        self.begin_path(ticket, scope, ActivePath::Native, now)
    }

    fn begin_public(&mut self, ticket: Ticket, scope: RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if !proof.matches(ticket.identity) { return false; }
        self.begin_path(ticket, scope, ActivePath::Public { proof, saving:false, synced_at:now }, now)
    }

    fn begin_path(&mut self, ticket: Ticket, scope: RecordingScope, path: ActivePath, now: Instant) -> bool {
        if self.pending(now) != Some(ticket)
            || scope.account != ticket.identity.owner || scope.app_id != ticket.identity.app
            || scope.session != ticket.identity.revision || scope.output.is_empty()
        { return false; }
        self.pending = None;
        self.active = Some((ticket, scope, now + CAPTURE_TTL, path));
        true
    }

    fn allowed(&self, ticket: Ticket, scope: &RecordingScope, now: Instant) -> bool {
        self.current_at(now) == Some(ticket.identity) && self.generation == ticket.generation
            && self.active.as_ref().is_some_and(|(active, live, expires, path)|
                *active == ticket && live == scope && now < *expires && *path == ActivePath::Native)
    }

    fn refresh_public(&mut self, ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if self.current_at(now) != Some(ticket.identity) || self.generation != ticket.generation
            || !proof.matches(ticket.identity)
        { return false; }
        let Some((active, live, expires, ActivePath::Public { proof: original, synced_at, .. })) = self.active.as_mut()
            else { return false; };
        if *active != ticket || &*live != scope || now >= *expires || *original != proof { return false; }
        *synced_at = now;
        true
    }

    fn accept_public(&mut self, ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if !self.refresh_public(ticket, scope, proof, now) { return false; }
        let Some((_, _, _, ActivePath::Public { saving, .. })) = self.active.as_mut() else { return false; };
        if *saving { return false; }
        *saving = true;
        true
    }

    fn public_phase_allowed(&self, ticket: Ticket, proof: PublicProof, saving: bool, now: Instant) -> bool {
        self.current_at(now) == Some(ticket.identity) && self.generation == ticket.generation
            && self.active.as_ref().is_some_and(|(active, _, expires, path)| {
                *active == ticket && now < *expires
                    && matches!(path, ActivePath::Public { proof: p, saving:phase, synced_at }
                        if *p == proof && *phase == saving
                            && now.checked_duration_since(*synced_at).is_some_and(|age| age < ROOT_TTL))
            })
    }

    fn public_saving_allowed(&self, ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
        self.public_phase_allowed(ticket,proof,true,now)
    }

    fn consume_public_receipt(&mut self, ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
        if !self.public_saving_allowed(ticket,proof,now) { return false; }
        self.finish(ticket);
        true
    }

    fn finish(&mut self, ticket: Ticket) {
        if self.pending == Some(ticket) { self.pending = None; }
        if self.active.as_ref().is_some_and(|(active, _, _, _)| *active == ticket) {
            self.active = None;
        }
    }
}

fn route() -> &'static Mutex<Route> {
    static ROUTE: OnceLock<Mutex<Route>> = OnceLock::new();
    ROUTE.get_or_init(Default::default)
}

pub(super) fn revoke() {
    route().lock().unwrap_or_else(|e| e.into_inner()).revoke();
}
pub(super) fn publish(identity: Option<Identity>, now: Instant) {
    route().lock().unwrap_or_else(|e| e.into_inner()).publish(identity, now);
}
pub(super) fn request(now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.request(now))
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn capture_pad_stamp() -> Option<PadStamp> {
    if !client::ingame::parent_screenshot_allowed() { return None; }
    route().lock().ok()?.stamp(Instant::now())
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn admit_pad_stamp(stamp: PadStamp, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.admit(stamp, now))
}
pub(super) fn expire(now: Instant) -> bool {
    let Ok(mut r) = route().lock() else { return false };
    if let Some(ticket) = r.pending && r.pending(now).is_none() {
        r.finish(ticket);
        return true;
    }
    if let Some((ticket, _, expires, _)) = r.active.as_ref() && now >= *expires {
        let ticket = *ticket;
        r.finish(ticket);
        return true;
    }
    false
}
pub(super) fn pending(now: Instant) -> Option<Ticket> {
    route().lock().ok()?.pending(now)
}
pub(super) fn active() -> Option<(Ticket, RecordingScope, ActivePath)> {
    route().lock().ok()?.active.as_ref().map(|(t, s, _, path)| (*t, s.clone(), *path))
}
pub(super) fn begin(ticket: Ticket, scope: RecordingScope, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.begin(ticket, scope, now))
}
pub(super) fn begin_public(ticket: Ticket, scope: RecordingScope, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.begin_public(ticket, scope, proof, now))
}
pub(super) fn refresh_public(ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.refresh_public(ticket, scope, proof, now))
}
pub(super) fn accept_public(ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.accept_public(ticket, scope, proof, now))
}
pub(super) fn public_awaiting_allowed(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|r| r.public_phase_allowed(ticket,proof,false,now))
}
pub(super) fn public_saving_allowed(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    // Worker only sees the sealed, recently revalidated ROOT proof. It must
    // never read UI state or try to acquire a new render/capture permission.
    route().try_lock().is_ok_and(|r| r.public_saving_allowed(ticket, proof, now))
}
pub(super) fn public_receipt_live(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|r| r.public_saving_allowed(ticket,proof,now))
}
pub(super) fn consume_public_receipt(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.consume_public_receipt(ticket,proof,now))
}
pub(super) fn allowed(ticket: Ticket, scope: &RecordingScope, now: Instant) -> bool {
    // Native capture may ask this while doing IO. Never wait on UI or read it.
    route().try_lock().is_ok_and(|r| r.allowed(ticket, scope, now))
}
pub(super) fn finish(ticket: Ticket) {
    if let Ok(mut r) = route().lock() { r.finish(ticket); }
}

#[cfg(test)]
pub(crate) fn synthetic_pad_stamp(now: Instant) -> PadStamp {
    let mut route = Route::default();
    route.publish(Some(Identity {
        owner: 11, login: 12, app: 13, revision: 14,
        login_generation: 15, game_instance: 16, include_ui: false,
    }), now);
    route.stamp(now).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn identity() -> Identity {
        Identity { owner: 11, login: 12, app: 13, revision: 14, login_generation: 15, game_instance: 16, include_ui: false }
    }
    fn scope() -> RecordingScope { RecordingScope { account: 11, app_id: 13, session: 14, output: "synthetic".into() } }

    #[test]
    fn explicit_once_only_current_scope_no_renewal_after_revoke() {
        let t = Instant::now();
        let mut route = Route::default();
        assert!(!route.request(t));
        route.publish(Some(identity()), t);
        assert!(route.request(t));
        assert!(!route.request(t));
        let ticket = route.pending(t).unwrap();
        let mut wrong = scope(); wrong.session += 1;
        assert!(!route.begin(ticket, wrong, t));
        assert!(route.begin(ticket, scope(), t));
        assert!(route.allowed(ticket, &scope(), t));
        assert!(!route.request(t));
        assert!(!route.begin(ticket, scope(), t));
        route.revoke();
        route.publish(Some(identity()), t);
        assert!(!route.allowed(ticket, &scope(), t));
        assert!(route.request(t));
        assert_ne!(route.pending(t), Some(ticket));
        route.finish(ticket);
        assert!(route.pending(t).is_some());
    }

    #[test]
    fn owner_login_focus_game_scope_and_preference_changes_kill_ticket() {
        let t = Instant::now();
        let mut routes = [identity(); 7];
        routes[0].owner += 1; routes[1].login += 1; routes[2].app += 1;
        routes[3].revision += 1; routes[4].login_generation += 1;
        routes[5].game_instance += 1; routes[6].include_ui = true;
        for changed in routes.into_iter().map(Some).chain([None]) {
            let mut route = Route::default();
            route.publish(Some(identity()), t); assert!(route.request(t));
            let ticket = route.pending(t).unwrap();
            assert!(route.begin(ticket, scope(), t));
            route.publish(changed, t);
            route.publish(Some(identity()), t);
            assert!(!route.allowed(ticket, &scope(), t));
            assert!(route.active.is_none());
        }
    }

    #[test]
    fn pad_stamp_is_bound_at_enqueue_and_cannot_be_replayed_or_restamped() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(identity()), t);
        let old = route.stamp(t).unwrap();
        assert!(route.pending(t).is_none()); // failed queue send is inert
        route.revoke();
        route.publish(Some(identity()), t);
        assert!(!route.admit(old, t));
        let fresh = route.stamp(t).unwrap();
        assert!(route.admit(fresh, t));
        let ticket = route.pending(t).unwrap();
        route.finish(ticket);
        assert!(!route.admit(fresh, t));
        let delayed = route.stamp(t).unwrap();
        route.publish(Some(identity()), t + ROOT_TTL / 2);
        assert!(!route.admit(delayed, t + ROOT_TTL));
        assert!(route.pending(t + ROOT_TTL).is_none());
    }

    fn public_identity() -> Identity { Identity { include_ui:true, ..identity() } }
    fn proof() -> PublicProof {
        PublicProof {
            scope: ManagedRenderScope { owner:11, app_id:13, playing_revision:14,
                output_generation:17, peer_pid:18, peer_start_ticks:19 },
            foreground_lease:(20,21), connection:22, chain:23, level:PerfOverlayLevel::FpsOnly,
        }
    }

    #[test]
    fn public_shot_has_no_native_fallback_and_only_one_same_proof_receipt() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(public_identity()), t);
        assert!(route.request(t));
        let ticket = route.pending(t).unwrap();
        assert_ne!(ticket.request_id(), 0);
        assert!(!route.begin(ticket, scope(), t));
        assert!(!route.begin_public(ticket, scope(), PublicProof { chain:0, ..proof() }, t));
        assert!(route.begin_public(ticket, scope(), proof(), t));
        assert!(!route.allowed(ticket, &scope(), t));
        assert!(!route.public_saving_allowed(ticket, proof(), t));
        assert!(!route.accept_public(ticket, &scope(), PublicProof { connection:24, ..proof() }, t));
        assert!(route.accept_public(ticket, &scope(), proof(), t));
        assert!(!route.accept_public(ticket, &scope(), proof(), t));
        assert!(route.public_saving_allowed(ticket, proof(), t));
        assert!(!route.public_saving_allowed(ticket, PublicProof { chain:24, ..proof() }, t));
        assert!(!route.request(t));
        assert!(route.consume_public_receipt(ticket,proof(),t));
        assert!(!route.consume_public_receipt(ticket,proof(),t));
        assert!(!route.public_saving_allowed(ticket, proof(), t));
        assert!(route.request(t));
        assert!(route.pending(t).unwrap().request_id() > ticket.request_id());
    }

    #[test]
    fn public_pending_and_save_retire_on_private_focus_generation_and_hud_loss() {
        let t = Instant::now();
        for p in [
            PublicProof { foreground_lease:(99,21), ..proof() },
            PublicProof { chain:99, ..proof() },
            PublicProof { level:PerfOverlayLevel::Off, ..proof() },
            PublicProof { scope:ManagedRenderScope { output_generation:99, ..proof().scope }, ..proof() },
        ] {
            let mut route=Route::default();
            route.publish(Some(public_identity()), t);
            assert!(route.request(t));
            let ticket=route.pending(t).unwrap();
            assert!(route.begin_public(ticket,scope(),proof(),t));
            assert!(!route.refresh_public(ticket,&scope(),p,t));
            assert!(route.accept_public(ticket,&scope(),proof(),t));
            route.publish(None,t);
            route.publish(Some(public_identity()),t);
            assert!(!route.public_saving_allowed(ticket,proof(),t));
        }
        let mut route=Route::default();
        route.publish(Some(public_identity()),t);
        assert!(route.request(t));
        let ticket=route.pending(t).unwrap();
        assert!(route.begin_public(ticket,scope(),proof(),t));
        assert!(route.accept_public(ticket,&scope(),proof(),t));
        route.publish(Some(public_identity()),t+ROOT_TTL/2);
        assert!(!route.public_saving_allowed(ticket,proof(),t+ROOT_TTL));
        assert!(route.refresh_public(ticket,&scope(),proof(),t+ROOT_TTL));
        assert!(route.public_saving_allowed(ticket,proof(),t+ROOT_TTL));
    }

    #[test]
    fn lost_root_heartbeat_does_not_rearm_old_request() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(identity()), t); assert!(route.request(t));
        let ticket = route.pending(t).unwrap();
        assert!(route.begin(ticket, scope(), t));
        assert!(!route.allowed(ticket, &scope(), t + ROOT_TTL));
        route.publish(Some(identity()), t + ROOT_TTL);
        assert!(!route.allowed(ticket, &scope(), t + ROOT_TTL));
    }
}
