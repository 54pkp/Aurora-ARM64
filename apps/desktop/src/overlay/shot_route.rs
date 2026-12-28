//! One explicit screenshot request, bound to the last live ROOT authority.
//! Neither a renderer payload nor a compositor observation grants consent.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::bigpicture::system::recording::RecordingScope;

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
    active: Option<(Ticket, RecordingScope, Instant)>,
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
        if self.pending(now) != Some(ticket)
            || scope.account != ticket.identity.owner || scope.app_id != ticket.identity.app
            || scope.session != ticket.identity.revision || scope.output.is_empty()
        { return false; }
        self.pending = None;
        self.active = Some((ticket, scope, now + CAPTURE_TTL));
        true
    }

    fn allowed(&self, ticket: Ticket, scope: &RecordingScope, now: Instant) -> bool {
        self.current_at(now) == Some(ticket.identity) && self.generation == ticket.generation
            && self.active.as_ref().is_some_and(|(active, live, expires)|
                *active == ticket && live == scope && now < *expires)
    }

    fn finish(&mut self, ticket: Ticket) {
        if self.pending == Some(ticket) { self.pending = None; }
        if self.active.as_ref().is_some_and(|(active, _, _)| *active == ticket) {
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
    if let Some((ticket, _, expires)) = r.active.as_ref() && now >= *expires {
        let ticket = *ticket;
        r.finish(ticket);
        return true;
    }
    false
}
pub(super) fn pending(now: Instant) -> Option<Ticket> {
    route().lock().ok()?.pending(now)
}
pub(super) fn active() -> Option<(Ticket, RecordingScope)> {
    route().lock().ok()?.active.as_ref().map(|(t, s, _)| (*t, s.clone()))
}
pub(super) fn begin(ticket: Ticket, scope: RecordingScope, now: Instant) -> bool {
    route().lock().is_ok_and(|mut r| r.begin(ticket, scope, now))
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
