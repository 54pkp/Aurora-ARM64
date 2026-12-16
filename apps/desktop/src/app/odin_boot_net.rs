//! Only delay the initial saved online sign-in when the dedicated session
//! starts before a default route, and retry a cold-boot TLS certificate
//! clock-skew failure only inside the bounded initial grace window. Never retry
//! an authentication or a dialog.
use std::{env, fs, io, time::{Duration, Instant}};

const CHECK: Duration = Duration::from_millis(250);
const LIMIT: Duration = Duration::from_secs(12);
const TLS_GRACE: Duration = Duration::from_secs(15);
const TLS_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_millis(750),
    Duration::from_millis(1500),
    Duration::from_millis(2500),
    Duration::from_millis(3000),
];
const MAX_TLS_RETRIES: usize = 5;

fn cold(uptime: &str) -> bool {
    uptime.split_ascii_whitespace().next().and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|seconds| (0.0..90.0).contains(&seconds))
}

fn usable(interface: &str, flags: &str) -> bool {
    // RTF_UP, without RTF_REJECT. Point-to-point routes need no gateway.
    interface != "lo" && u32::from_str_radix(flags, 16).is_ok_and(|bits| bits & 0x201 == 1)
}

// Unknown input is not evidence that the system lacks a route.
fn missing(v4: &str, v6: &str) -> bool {
    let mut lines = v4.lines();
    if !lines.next().is_some_and(|h| h.split_ascii_whitespace().take(2).eq(["Iface", "Destination"])) {
        return false;
    }
    for line in lines {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [iface, dest, _, flags, _, _, _, mask, ..] = fields.as_slice() else { return false };
        if *dest == "00000000" && *mask == "00000000" && usable(iface, flags) {
            return false;
        }
    }
    for line in v6.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [dest, prefix, _, _, _, _, _, _, flags, iface] = fields.as_slice() else { return false };
        if *dest == "00000000000000000000000000000000" && *prefix == "00" && usable(iface, flags) {
            return false;
        }
    }
    true
}

fn no_route() -> bool {
    let Ok(v4) = fs::read_to_string("/proc/self/net/route") else { return false };
    let v6 = match fs::read_to_string("/proc/self/net/ipv6_route") {
        Ok(v6) => v6,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(), // IPv6 disabled
        Err(_) => return false,
    };
    missing(&v4, &v6)
}

/// Non-blocking read-only check for a usable non-loopback IPv4/IPv6 default route.
/// Reused by post-wake reconnect grace to share boot-time route settling discipline.
pub(super) fn has_default_route() -> bool {
    !no_route()
}

pub(super) struct Wait {
    account: String,
    owner: u64,
    next: Instant,
    deadline: Instant,
    seen_route: bool,
    dispatched: bool,
    retry_deadline: Instant,
    retry_attempts: usize,
    retry_at: Option<Instant>,
}

impl Wait {
    pub(super) fn start(account: &str, owner: u64) -> Option<Self> {
        if owner == 0 || env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var_os("WAYLAND_DISPLAY").is_none_or(|s| s.is_empty())
            || ["AURORA_WAYLAND_PROBE", "AURORA_ISOLATED_PROBE", "AURORA_MENU_PROBE", "STEAMINRUST_PROXY"]
                .iter().any(|key| env::var_os(key).is_some())
            || env::args_os().any(|arg| arg == "--no-local" || arg == "--demo")
            || !fs::read_to_string("/proc/uptime").is_ok_and(|s| cold(&s))
        {
            return None;
        }
        let now = Instant::now();
        if no_route() {
            Some(Self::new(account, owner, now))
        } else {
            Some(Self::with_ready_route(account, owner, now))
        }
    }

    fn new(account: &str, owner: u64, now: Instant) -> Self {
        Self {
            account: account.to_owned(),
            owner,
            next: now + CHECK,
            deadline: now + LIMIT,
            seen_route: false,
            dispatched: false,
            retry_deadline: now + TLS_GRACE,
            retry_attempts: 0,
            retry_at: None,
        }
    }

    fn with_ready_route(account: &str, owner: u64, now: Instant) -> Self {
        let mut wait = Self::new(account, owner, now);
        wait.seen_route = true;
        wait.next = now;
        wait
    }

    fn mark_dispatched(&mut self) {
        self.dispatched = true;
    }

    /// Schedule a retry only for a TLS certificate clock-skew failure inside
    /// the bounded cold-boot grace window. `None` leaves the real error intact.
    fn next_tls_retry(&mut self, now: Instant, message: &str) -> Option<Duration> {
        if !crate::odin_resume::recovery::is_transient_tls_clock_skew_error(message) {
            return None;
        }
        if now >= self.retry_deadline || self.retry_attempts >= MAX_TLS_RETRIES {
            return None;
        }
        let step = TLS_RETRY_BACKOFFS
            .get(self.retry_attempts)
            .or_else(|| TLS_RETRY_BACKOFFS.last())
            .copied()
            .unwrap_or(Duration::from_secs(2));
        if self.retry_deadline.saturating_duration_since(now) < step {
            return None;
        }
        self.retry_attempts += 1;
        self.retry_at = Some(now + step);
        Some(step)
    }

    fn retry_wait(&self, now: Instant) -> Option<Duration> {
        self.retry_at.map(|at| at.saturating_duration_since(now))
    }

    fn retry_due(&mut self, now: Instant) -> bool {
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            true
        } else {
            false
        }
    }

    fn owns(&self, form: &crate::login::LoginForm) -> bool {
        form.signing_in.as_deref() == Some(self.account.as_str()) && form.saved_focus == Some(self.owner)
            && !form.cancelling && !form.submitted && !form.loading_offline && form.connection_error.is_none()
            && form.offline_once == crate::login::OfflineOnce::Normal
    }

    fn check(&mut self, now: Instant, no_route: impl FnOnce() -> bool) -> Option<Duration> {
        if now >= self.deadline {
            return None; // allow the original attempt and normal offline/error handling
        }
        if now >= self.next {
            let ready = !no_route();
            if ready && self.seen_route {
                return None;
            }
            self.seen_route = ready;
            self.next = now + CHECK;
        }
        Some(self.next.min(self.deadline) - now)
    }
}

// Run after login input. CancelLogin is still acknowledged by the ordinary
// client command loop even when no LoginSaved was dispatched.
pub(super) fn finish_frame(app: &mut super::SteamApp, ctx: &egui::Context) {
    let Some(mut wait) = app.boot_net.take() else { return };
    let now = Instant::now();

    // A cold-boot TLS certificate clock-skew failure arrives as a login
    // ConnectionError. Retry it only inside the bounded grace window and only
    // while the untouched saved splash is still wanted; auth errors surface.
    if wait.dispatched
        && app.login.connection_error.as_ref().is_some_and(|err| err.account.eq_ignore_ascii_case(&wait.account))
    {
        let retryable = !app.login.cancelling
            && !app.login.loading_offline
            && app.login.offline_once == crate::login::OfflineOnce::Normal
            && wanted(app, &wait)
            && !ctx.input(|i| i.viewport().close_requested())
            && app.resume.as_ref().is_none_or(|r| !(r.preparing() || r.has_pending()));
        if retryable {
            let message = app.login.connection_error.as_ref().map(|err| err.message.clone()).unwrap_or_default();
            if let Some(delay) = wait.next_tls_retry(now, &message) {
                app.login.connection_error = None;
                app.login.signing_in = Some(wait.account.clone());
                app.login.loading_offline = false;
                app.login.submitted = false;
                app.boot_net = Some(wait);
                ctx.request_repaint_after(delay);
                return;
            }
        }
        // Retries exhausted, non-retryable or user changed intent: leave the
        // real ConnectionError untouched so the normal UI surfaces it.
        return;
    }

    let wanted_now = wanted(app, &wait) && !ctx.input(|i| i.viewport().close_requested());
    let form = &mut app.login;
    if !wait.owns(form) || app.state.phase != client::state::Phase::LoggedOut || app.state.steam_id != 0
    {
        return;
    }
    if !wanted_now {
        form.signing_in = None;
        form.splash_offline_ready = false;
        ctx.request_repaint();
        return;
    }
    if app.resume.as_ref().is_some_and(|r| r.preparing() || r.has_pending()) {
        app.boot_net = Some(wait);
        return;
    }
    if wait.dispatched {
        if wait.retry_due(now) {
            app.client.auto_login_saved(wait.account.clone());
        }
        if wait.retry_at.is_some() {
            let delay = wait.retry_wait(now).unwrap_or_default();
            app.boot_net = Some(wait);
            ctx.request_repaint_after(delay);
            return;
        }
        if now < wait.retry_deadline {
            app.boot_net = Some(wait);
        }
        return;
    }
    if let Some(delay) = wait.check(now, no_route) {
        app.boot_net = Some(wait);
        ctx.request_repaint_after(delay);
        return;
    }
    wait.mark_dispatched();
    // If a default route arrived before the deadline, DNS resolution can still
    // lag a few seconds behind NetworkManager; allow bounded auto-connect retries.
    // If the route wait itself timed out, do a single attempt without doubling delay.
    if now >= wait.deadline {
        app.client.send(client::Command::LoginSaved { account: wait.account.clone() });
    } else {
        app.client.auto_login_saved(wait.account.clone());
    }
    // Keep watching for a cold-boot TLS clock-skew ConnectionError within the
    // same bounded initial grace window.
    if now < wait.retry_deadline {
        app.boot_net = Some(wait);
    }
}

fn wanted(app: &super::SteamApp, wait: &Wait) -> bool {
    !app.exiting && !app.confirm_exit && !app.demo && !app.prefs.ask_account
        && !app.prefs.wants_offline && !app.prefs.auto_offline
        && app.prefs.auto_login.as_ref() == Some(&wait.account)
        && app.state.phase == client::state::Phase::LoggedOut && app.state.steam_id == 0
        && app.saved.iter().any(|s| s.steam_id == wait.owner && s.account_name == wait.account)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n";
    const V6: &str = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000000 00000000 00000003 wlan0\n";

    #[test]
    fn cold_start_requires_a_known_short_uptime() {
        assert!(cold("10.21 44.31\n"));
        for value in ["90.00 15", "604800", "", "not-ready", "-1", "NaN"] {
            assert!(!cold(value));
        }
    }

    #[test]
    fn either_ip_family_can_start_without_waiting() {
        let row = "wlan0 00000000 0100000A 0003 0 0 600 00000000 0 0 0\n";
        assert!(!missing(&format!("{HEADER}{row}"), ""));
        assert!(!missing(HEADER, V6));
        assert!(!missing(&format!("{HEADER}{}", row.replace("0003", "0001")), ""));
        assert!(!missing("", ""));
        assert!(!missing(HEADER, "bad line"));
    }

    #[test]
    fn local_down_and_rejected_routes_do_not_release_the_wait() {
        let local = "wlan0 0000000A 00000000 0001 0 0 600 00FFFFFF 0 0 0\n";
        let down = "wlan0 00000000 0100000A 0000 0 0 600 00000000 0 0 0\n";
        assert!(missing(HEADER, ""));
        assert!(missing(&format!("{HEADER}{local}{down}"), &V6.replace("wlan0", "lo")));
        assert!(missing(HEADER, &V6.replace("00000003", "00000201")));
        assert!(missing(HEADER, &V6.replacen(" 00 ", " 40 ", 1)));
    }

    #[test]
    fn bounded_route_checks_require_settling_without_repeated_frame_reads() {
        let start = Instant::now();
        let mut wait = Wait::new("fixture", 7, start);
        assert_eq!(wait.check(start, || panic!("early probe")), Some(CHECK));
        assert_eq!(wait.check(start + CHECK, || false), Some(CHECK));
        assert_eq!(wait.check(start + CHECK, || panic!("duplicate probe")), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 2, || true), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 3, || false), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 4, || false), None);
        let mut never_ready = Wait::new("fixture", 7, start);
        assert_eq!(never_ready.check(start + LIMIT, || panic!("late probe")), None);
    }

    #[test]
    fn only_the_untouched_saved_splash_can_dispatch() {
        let wait = Wait::new("fixture", 7, Instant::now());
        let mut form = crate::login::LoginForm::default();
        form.signing_in = Some("fixture".into());
        form.saved_focus = Some(7);
        assert!(wait.owns(&form));
        form.saved_focus = Some(8);
        assert!(!wait.owns(&form));
        form.saved_focus = Some(7);
        form.submitted = true;
        assert!(!wait.owns(&form));
        form.submitted = false;
        form.loading_offline = true;
        assert!(!wait.owns(&form));
        form.loading_offline = false;
        form.offline_once = crate::login::OfflineOnce::Picker;
        assert!(!wait.owns(&form));
        form.offline_once = crate::login::OfflineOnce::Normal;
        let _ = form.cancel_login();
        assert!(!wait.owns(&form));
    }

    #[test]
    fn tls_cert_clock_skew_retries_only_inside_the_cold_boot_grace_window() {
        let start = Instant::now();
        let mut wait = Wait::new("fixture", 7, start);
        wait.mark_dispatched();
        let msg = "TLS error: certificate verify failed";
        let t = start + Duration::from_secs(1);
        let delay = wait
            .next_tls_retry(t, msg)
            .expect("cold-boot TLS clock skew must retry inside the grace window");
        assert_eq!(delay, TLS_RETRY_BACKOFFS[0]);
        assert_eq!(wait.retry_at, Some(t + delay));
        assert_eq!(wait.retry_wait(t), Some(delay));
        assert!(!wait.retry_due(t + delay - Duration::from_millis(1)));
        assert!(wait.retry_due(t + delay));
        assert_eq!(wait.retry_at, None);

        // At the 15s boundary the retry is refused so the real error surfaces.
        let mut expired = Wait::new("fixture", 7, start);
        expired.mark_dispatched();
        assert_eq!(expired.next_tls_retry(start + TLS_GRACE, msg), None);
        assert!(expired.retry_at.is_none());
        assert_eq!(expired.retry_attempts, 0);
    }

    #[test]
    fn tls_cert_clock_skew_exhaustion_and_auth_errors_surface_the_original_error() {
        let start = Instant::now();
        for msg in [
            "Access denied (saved login may have been revoked)",
            "Invalid password",
            "Steam Guard code required",
            "Account logon denied",
        ] {
            let mut auth = Wait::new("fixture", 7, start);
            auth.mark_dispatched();
            assert_eq!(auth.next_tls_retry(start + Duration::from_secs(1), msg), None);
            assert!(auth.retry_at.is_none());
            assert_eq!(auth.retry_attempts, 0);
        }

        let msg = "TLS error: certificate verify failed";
        let mut wait = Wait::new("fixture", 7, start);
        wait.mark_dispatched();
        let mut now = start + Duration::from_secs(1);
        let mut retries = 0usize;
        while let Some(delay) = wait.next_tls_retry(now, msg) {
            retries += 1;
            now += delay;
            assert!(wait.retry_due(now));
            assert!(now.saturating_duration_since(start) <= TLS_GRACE);
        }
        assert_eq!(retries, MAX_TLS_RETRIES);
        assert_eq!(wait.next_tls_retry(now, msg), None);
    }

    #[test]
    fn cold_boot_with_a_ready_route_dispatches_immediately_but_keeps_watching() {
        let start = Instant::now();
        let mut ready = Wait::with_ready_route("fixture", 7, start);
        assert_eq!(ready.check(start, || false), None);
        ready.mark_dispatched();
        assert!(ready
            .next_tls_retry(start + Duration::from_secs(1), "certificate is not valid")
            .is_some());
    }
}
