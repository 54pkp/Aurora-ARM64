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

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum RouteSample {
    Ready,
    Missing,
    Unknown,
}

fn usable(interface: &str, flags: &str) -> Option<bool> {
    // RTF_UP, without RTF_REJECT. Point-to-point routes need no gateway.
    let bits = u32::from_str_radix(flags, 16).ok()?;
    Some(interface != "lo" && bits & 0x201 == 1)
}

fn ipv4_default(v4: &str) -> Option<bool> {
    let mut lines = v4.lines();
    if !lines.next()?.split_ascii_whitespace().take(2).eq(["Iface", "Destination"]) {
        return None;
    }
    let mut readable = true;
    for line in lines {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [iface, dest, _, flags, _, _, _, mask, ..] = fields.as_slice() else {
            readable = false;
            continue;
        };
        if *dest == "00000000" && *mask == "00000000" {
            match usable(iface, flags) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => readable = false,
            }
        }
    }
    readable.then_some(false)
}

fn ipv6_default(v6: &str) -> Option<bool> {
    let mut readable = true;
    for line in v6.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [dest, prefix, _, _, _, _, _, _, flags, iface] = fields.as_slice() else {
            readable = false;
            continue;
        };
        if *dest == "00000000000000000000000000000000" && *prefix == "00" {
            match usable(iface, flags) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => readable = false,
            }
        }
    }
    readable.then_some(false)
}

fn route_sample(v4: Option<&str>, v6: Option<&str>) -> RouteSample {
    match (v4.and_then(ipv4_default), v6.and_then(ipv6_default)) {
        (Some(true), _) | (_, Some(true)) => RouteSample::Ready,
        (Some(false), Some(false)) => RouteSample::Missing,
        _ => RouteSample::Unknown,
    }
}

fn read_route_sample() -> RouteSample {
    let v4 = fs::read_to_string("/proc/self/net/route").ok();
    let v6 = match fs::read_to_string("/proc/self/net/ipv6_route") {
        Ok(v6) => Some(v6),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(String::new()), // IPv6 disabled
        Err(_) => None,
    };
    route_sample(v4.as_deref(), v6.as_deref())
}

/// The post-wake caller uses a fail-open gate: only a proven absence delays its attempt.
/// It must not be used as positive route evidence for the boot settling check.
pub(super) fn has_default_route() -> bool {
    read_route_sample() != RouteSample::Missing
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum RouteSettle {
    UnobservedAtStart,
    NeedReady,
    SeenReady,
}

pub(super) struct Wait {
    account: String,
    owner: u64,
    next: Instant,
    deadline: Instant,
    route_settle: RouteSettle,
    dispatched: bool,
    retry_deadline: Instant,
    retry_attempts: usize,
    retry: Option<TlsRetry>,
}

struct TlsRetry {
    at: Instant,
    visit: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum RetryUi {
    Waiting(Duration),
    Submitted,
    Retired,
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
        Some(Self::for_initial_sample(account, owner, now, read_route_sample()))
    }

    #[cfg(test)]
    pub(super) fn expired_for_test(account: &str, owner: u64) -> Self {
        let now = Instant::now();
        let mut wait = Self::new(account, owner, now);
        wait.deadline = now; // No real route or system query.
        wait
    }

    fn new(account: &str, owner: u64, now: Instant) -> Self {
        Self {
            account: account.to_owned(),
            owner,
            next: now + CHECK,
            deadline: now + LIMIT,
            route_settle: RouteSettle::NeedReady,
            dispatched: false,
            retry_deadline: now + TLS_GRACE,
            retry_attempts: 0,
            retry: None,
        }
    }

    fn for_initial_sample(account: &str, owner: u64, now: Instant, initial: RouteSample) -> Self {
        let mut wait = Self::new(account, owner, now);
        match initial {
            RouteSample::Missing => {}
            RouteSample::Ready => {
                wait.route_settle = RouteSettle::SeenReady;
                wait.next = now;
            }
            RouteSample::Unknown => {
                wait.route_settle = RouteSettle::UnobservedAtStart;
                wait.next = now;
            }
        }
        wait
    }

    fn mark_dispatched(&mut self) {
        self.dispatched = true;
    }

    /// The real error stays visible through backoff. Only a successful queue
    /// admission for this exact card may replace it with a saved-login splash.
    fn schedule_retry(&mut self, now: Instant, visit: u64, message: &str) -> bool {
        if !self.dispatched || visit == 0 || self.retry.is_some()
            || !crate::odin_resume::recovery::is_transient_tls_clock_skew_error(message)
            || self.retry_attempts >= MAX_TLS_RETRIES
        {
            return false;
        }
        let backoff = TLS_RETRY_BACKOFFS[self.retry_attempts.min(TLS_RETRY_BACKOFFS.len() - 1)];
        let at = now + backoff;
        if at >= self.retry_deadline {
            return false;
        }
        self.retry_attempts += 1;
        self.retry = Some(TlsRetry { at, visit });
        true
    }

    fn advance_retry(
        &mut self,
        form: &mut crate::login::LoginForm,
        now: Instant,
        admit: impl FnOnce(client::Command) -> bool,
    ) -> RetryUi {
        if form.saved_focus != Some(self.owner) || form.cancelling || form.submitted
            || form.adding || form.signing_in.is_some() || form.loading_offline
            || form.manual_connection_retry || form.recovery_notice.is_some()
            || form.offline_once != crate::login::OfflineOnce::Normal
        {
            self.retry = None;
            return RetryUi::Retired;
        }
        let Some(visit) = form.connection_visit() else {
            self.retry = None;
            return RetryUi::Retired;
        };
        let Some(card) = form.connection_error.as_ref()
            .filter(|card| card.account.eq_ignore_ascii_case(&self.account))
        else {
            self.retry = None;
            return RetryUi::Retired;
        };
        if self.retry.is_none() && !self.schedule_retry(now, visit, &card.message) {
            return RetryUi::Retired;
        }
        let Some(retry) = self.retry.take() else { return RetryUi::Retired };
        if now >= self.retry_deadline || retry.visit != visit {
            return RetryUi::Retired;
        }
        if now < retry.at {
            let remaining = retry.at - now;
            self.retry = Some(retry);
            return RetryUi::Waiting(remaining);
        }

        let account = self.account.clone();
        // This retry already owns its bounded backoff; don't start a second
        // automatic connect loop inside it or ignore a closed engine queue.
        if !admit(client::Command::LoginSaved { account: account.clone() }) {
            return RetryUi::Retired;
        }
        form.retire_recovery_card();
        form.signing_in = Some(account);
        RetryUi::Submitted
    }

    fn owns(&self, form: &crate::login::LoginForm) -> bool {
        form.signing_in.as_deref() == Some(self.account.as_str()) && form.saved_focus == Some(self.owner)
            && !form.cancelling && !form.submitted && !form.adding && !form.loading_offline
            && !form.manual_connection_retry && form.connection_error.is_none()
            && form.offline_once == crate::login::OfflineOnce::Normal
    }

    /// Retire only this still-current splash if no command entered the mailbox.
    fn retire_unadmitted(&self, form: &mut crate::login::LoginForm) -> bool {
        if !self.owns(form) { return false; }
        form.signing_in = None;
        form.splash_offline_ready = false;
        true
    }

    fn check(&mut self, now: Instant, sample: impl FnOnce() -> RouteSample) -> Option<Duration> {
        if now >= self.deadline {
            return None; // allow the original attempt and normal offline/error handling
        }
        if now >= self.next {
            self.route_settle = match (self.route_settle, sample()) {
                (RouteSettle::SeenReady, RouteSample::Ready) => return None,
                // Preserve the original fast fallback when route information is
                // unavailable from the start. This is not a positive sample.
                (RouteSettle::UnobservedAtStart, RouteSample::Unknown) => return None,
                (_, RouteSample::Ready) => RouteSettle::SeenReady,
                (_, RouteSample::Missing | RouteSample::Unknown) => RouteSettle::NeedReady,
            };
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

    let wanted_now = wanted(app, &wait) && !ctx.input(|i| i.viewport().close_requested());
    // A visible admitted error outranks startup. Let normal input handle it
    // first, then retry only if that exact card remains current after input.
    if wait.dispatched && (wait.retry.is_some() || app.login.connection_error.is_some()) {
        if !wanted_now || app.resume.as_ref().is_some_and(|r| r.preparing() || r.has_pending()) {
            return;
        }
        if app.startup_offline_failure_pending() {
            // A full readiness probe may still select the original one-time
            // fallback for this same failure. Never enqueue a retry over it.
            app.boot_net = Some(wait);
            return;
        }
        let client = &app.client;
        match wait.advance_retry(&mut app.login, now, |cmd| client.try_login_recovery(cmd)) {
            RetryUi::Waiting(delay) => {
                app.boot_net = Some(wait);
                ctx.request_repaint_after(delay);
            }
            RetryUi::Submitted => {
                app.boot_net = Some(wait);
                ctx.request_repaint();
            }
            RetryUi::Retired => {}
        }
        return;
    }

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
        if now < wait.retry_deadline {
            app.boot_net = Some(wait);
        }
        return;
    }
    if let Some(delay) = wait.check(now, read_route_sample) {
        app.boot_net = Some(wait);
        ctx.request_repaint_after(delay);
        return;
    }
    // If a default route arrived before the deadline, DNS resolution can still
    // lag a few seconds behind NetworkManager; allow bounded auto-connect retries.
    // If the route wait itself timed out, do a single attempt without doubling delay.
    if !app.client.try_startup_saved_login(wait.account.clone(), now < wait.deadline) {
        if wait.retire_unadmitted(form) {
            ctx.request_repaint();
        }
        return;
    }
    wait.mark_dispatched();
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
        assert_eq!(route_sample(Some(&format!("{HEADER}{row}")), Some("")), RouteSample::Ready);
        assert_eq!(route_sample(Some(HEADER), Some(V6)), RouteSample::Ready);
        assert_eq!(route_sample(Some(&format!("{HEADER}{}", row.replace("0003", "0001"))), Some("")), RouteSample::Ready);
        assert_eq!(route_sample(Some(""), Some("")), RouteSample::Unknown);
        assert_eq!(route_sample(Some(HEADER), Some("bad line")), RouteSample::Unknown);
    }

    #[test]
    fn local_down_and_rejected_routes_do_not_release_the_wait() {
        let local = "wlan0 0000000A 00000000 0001 0 0 600 00FFFFFF 0 0 0\n";
        let down = "wlan0 00000000 0100000A 0000 0 0 600 00000000 0 0 0\n";
        assert_eq!(route_sample(Some(HEADER), Some("")), RouteSample::Missing);
        assert_eq!(route_sample(Some(&format!("{HEADER}{local}{down}")), Some(&V6.replace("wlan0", "lo"))), RouteSample::Missing);
        assert_eq!(route_sample(Some(HEADER), Some(&V6.replace("00000003", "00000201"))), RouteSample::Missing);
        assert_eq!(route_sample(Some(HEADER), Some(&V6.replacen(" 00 ", " 40 ", 1))), RouteSample::Missing);
    }

    #[test]
    fn bounded_route_checks_require_settling_without_repeated_frame_reads() {
        let start = Instant::now();
        let mut wait = Wait::new("fixture", 7, start);
        assert_eq!(wait.check(start, || panic!("early probe")), Some(CHECK));
        assert_eq!(wait.check(start + CHECK, || RouteSample::Ready), Some(CHECK));
        assert_eq!(wait.check(start + CHECK, || panic!("duplicate probe")), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 2, || RouteSample::Missing), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 3, || RouteSample::Ready), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 4, || RouteSample::Ready), None);
        let mut never_ready = Wait::new("fixture", 7, start);
        assert_eq!(never_ready.check(start + LIMIT, || panic!("late probe")), None);
    }

    #[test]
    fn m46z_unknown_probe_cannot_be_second_positive_boot_sample() {
        let start = Instant::now();
        let mut wait = Wait::new("fixture", 7, start);
        let ready = || route_sample(Some(HEADER), Some(V6));
        let unknown = || route_sample(Some(HEADER), Some("read interrupted"));
        assert_eq!(wait.check(start + CHECK, ready), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 2, unknown), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 3, ready), Some(CHECK));
        assert_eq!(wait.check(start + CHECK * 4, ready), None);
    }

    #[test]
    fn m46z_initial_unknown_is_fail_open_without_becoming_a_ready_sample() {
        let start = Instant::now();
        let mut unavailable = Wait::for_initial_sample("fixture", 7, start, RouteSample::Unknown);
        assert_eq!(unavailable.check(start, || RouteSample::Unknown), None);
        let mut recovering = Wait::for_initial_sample("fixture", 7, start, RouteSample::Unknown);
        assert_eq!(recovering.check(start, || RouteSample::Ready), Some(CHECK));
        assert_eq!(recovering.check(start + CHECK, || RouteSample::Ready), None);
        let mut flapping = Wait::for_initial_sample("fixture", 7, start, RouteSample::Ready);
        assert_eq!(flapping.check(start, || RouteSample::Unknown), Some(CHECK));
        assert_eq!(flapping.check(start + LIMIT, || panic!("late probe")), None);
    }

    #[test]
    fn m46z_either_family_can_prove_ready_without_an_unreadable_peer() {
        let row = "wlan0 00000000 0100000A 0003 0 0 600 00000000 0 0 0\n";
        assert_eq!(route_sample(None, Some(V6)), RouteSample::Ready);
        assert_eq!(route_sample(Some(&format!("{HEADER}{row}")), None), RouteSample::Ready);
        assert_eq!(route_sample(None, Some("")), RouteSample::Unknown);
        assert_eq!(route_sample(Some(HEADER), None), RouteSample::Unknown);
        assert_eq!(route_sample(Some(&format!("{HEADER}{}", row.replace("0003", "garbage"))), Some("")), RouteSample::Unknown);
    }

    #[test]
    fn late_wifi_default_recovers_before_the_boot_deadline_but_not_at_it() {
        let start = Instant::now();
        let local = format!(
            "{HEADER}wlan0 0000000A 00000000 0001 0 0 600 00FFFFFF 0 0 0\n"
        );
        let rejected = V6.replace("00000003", "00000201").replace("wlan0", "lo");
        let v4_default = format!(
            "{local}wlan0 00000000 0100000A 0003 0 0 600 00000000 0 0 0\n"
        );
        let initial = route_sample(Some(&local), Some(&rejected));
        assert_eq!(initial, RouteSample::Missing);

        for (family, v4, v6) in [
            ("IPv4", Some(v4_default.as_str()), None),
            ("IPv6", None, Some(V6)),
        ] {
            let ready = || route_sample(v4, v6);
            let unknown = || route_sample(Some(&local), Some("read interrupted"));
            assert_eq!(ready(), RouteSample::Ready, "{family}");
            assert_eq!(unknown(), RouteSample::Unknown);

            let mut wait = Wait::for_initial_sample("fixture", 7, start, initial);
            assert_eq!(wait.check(start, || panic!("early probe")), Some(CHECK));
            assert_eq!(wait.check(start + LIMIT - CHECK * 4, ready), Some(CHECK), "{family}");
            assert_eq!(wait.check(start + LIMIT - CHECK * 3, unknown), Some(CHECK), "{family}");
            assert_eq!(
                wait.check(start + LIMIT - CHECK * 2, ready),
                Some(CHECK),
                "{family}: first stable sample was released too early",
            );
            assert_eq!(wait.check(start + LIMIT - CHECK, ready), None, "{family}");

            let mut too_late = Wait::for_initial_sample("fixture", 7, start, initial);
            assert_eq!(too_late.check(start + LIMIT - CHECK, ready), Some(CHECK), "{family}");
            assert_eq!(
                too_late.check(start + LIMIT, || panic!("deadline tried to poll")),
                None,
                "{family}: the existing fallback deadline must still release the wait",
            );
        }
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
    fn m50k_unadmitted_splash_retirement_is_owned_and_single_use() {
        let wait = Wait::new("fixture", 7, Instant::now());
        let mut form = crate::login::LoginForm::default();
        form.signing_in = Some("fixture".into());
        form.saved_focus = Some(7);
        form.splash_offline_ready = true;
        assert!(wait.retire_unadmitted(&mut form));
        assert!(form.signing_in.is_none());
        assert!(!form.splash_offline_ready);
        assert!(!wait.retire_unadmitted(&mut form));

        for (account, owner, cancelling, manual) in [
            ("other", 7, false, false),
            ("fixture", 8, false, false),
            ("fixture", 7, true, false),
            ("fixture", 7, false, true),
        ] {
            form.signing_in = Some(account.into());
            form.saved_focus = Some(owner);
            form.splash_offline_ready = true;
            form.cancelling = cancelling;
            form.manual_connection_retry = manual;
            assert!(!wait.retire_unadmitted(&mut form));
            assert_eq!(form.signing_in.as_deref(), Some(account));
            assert!(form.splash_offline_ready);
        }
    }

    const TLS: &str = "TLS error: certificate verify failed";

    fn failed(at: Instant, message: &str) -> (Wait, crate::login::LoginForm) {
        let mut wait = Wait::for_initial_sample("fixture", 7, at, RouteSample::Ready);
        wait.mark_dispatched();
        let mut form = crate::login::LoginForm::default();
        form.saved_focus = Some(7);
        form.finish_failed_recovery(crate::offline_ui::ConnectionError {
            account: "fixture".into(), message: message.into(), offline_ready: true,
        });
        (wait, form)
    }

    #[test]
    fn w52_startup_tls_error_stays_drawable_until_one_real_queue_admission() {
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        let step = TLS_RETRY_BACKOFFS[0];
        let (mut wait, mut form) = failed(start, TLS);
        let old = form.connection_visit().unwrap();
        assert_eq!(wait.advance_retry(&mut form, now, |_| panic!("early admission")), RetryUi::Waiting(step));
        assert!(form.owns_connection_visit(old));
        assert_eq!(form.connection_error.as_ref().unwrap().message, TLS);
        assert_eq!(wait.advance_retry(&mut form, now + step / 2, |_| panic!("early admission")),
            RetryUi::Waiting(step - step / 2));
        assert_eq!(wait.advance_retry(&mut form, now + step, |cmd| {
            matches!(cmd, client::Command::LoginSaved { account } if account == "fixture")
        }), RetryUi::Submitted);
        assert!(!form.owns_connection_visit(old));
        assert_eq!(form.signing_in.as_deref(), Some("fixture"));
        assert_eq!(wait.retry_attempts, 1);
        assert!(wait.retry.is_none());
    }

    #[test]
    fn w52_startup_tls_expiry_or_closed_queue_preserves_the_error_and_never_submits_late() {
        let start = Instant::now();
        for expired in [false, true] {
            let (mut wait, mut form) = failed(start, TLS);
            let old = form.connection_visit().unwrap();
            let early = start + Duration::from_secs(1);
            assert!(matches!(wait.advance_retry(&mut form, early, |_| unreachable!()), RetryUi::Waiting(_)));
            let mut sends = 0;
            let now = if expired { start + TLS_GRACE } else { early + TLS_RETRY_BACKOFFS[0] };
            assert_eq!(wait.advance_retry(&mut form, now, |_| { sends += 1; false }), RetryUi::Retired);
            assert_eq!(sends, usize::from(!expired));
            assert!(form.owns_connection_visit(old));
            assert!(form.signing_in.is_none());
            assert!(form.connection_error.as_ref().unwrap().offline_ready);
        }

        let (mut wait, mut form) = failed(start, TLS);
        let just_too_late = start + TLS_GRACE - TLS_RETRY_BACKOFFS[0];
        assert_eq!(wait.advance_retry(&mut form, just_too_late, |_| unreachable!()), RetryUi::Retired);
    }

    #[test]
    fn w52_startup_tls_delay_does_not_retry_after_back_explicit_retry_or_card_replacement() {
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        for boundary in 0..4 {
            let (mut wait, mut form) = failed(start, TLS);
            assert!(matches!(wait.advance_retry(&mut form, now, |_| unreachable!()), RetryUi::Waiting(_)));
            match boundary {
                0 => form.back_from_recovery(),
                1 => assert!(form.enqueue_recovery("fixture".into(), 7, crate::login::RecoveryIntent::Retry, |_| true)),
                2 => form.finish_failed_recovery(crate::offline_ui::ConnectionError {
                    account: "fixture".into(), message: TLS.into(), offline_ready: true,
                }),
                _ => form.saved_focus = Some(8),
            }
            assert_eq!(wait.advance_retry(&mut form, now + TLS_RETRY_BACKOFFS[0], |_| {
                panic!("retired card reached the queue")
            }), RetryUi::Retired);
        }
    }

    #[test]
    fn w52_startup_tls_auth_errors_and_exhaustion_surface_the_actual_card() {
        let start = Instant::now();
        for msg in [
            "Access denied (saved login may have been revoked)",
            "Invalid password",
            "Steam Guard code required",
            "Account logon denied",
        ] {
            let (mut wait, mut form) = failed(start, msg);
            assert_eq!(wait.advance_retry(&mut form, start, |_| unreachable!()), RetryUi::Retired);
            assert_eq!(form.connection_error.as_ref().unwrap().message, msg);
            assert!(wait.retry.is_none());
        }

        let (mut wait, mut form) = failed(start, TLS);
        let mut now = start + Duration::from_secs(1);
        for _ in 0..MAX_TLS_RETRIES {
            let RetryUi::Waiting(delay) = wait.advance_retry(&mut form, now, |_| unreachable!())
            else { panic!("expected bounded backoff") };
            now += delay;
            assert_eq!(wait.advance_retry(&mut form, now, |_| true), RetryUi::Submitted);
            form.finish_failed_recovery(crate::offline_ui::ConnectionError {
                account: "fixture".into(), message: TLS.into(), offline_ready: true,
            });
        }
        assert_eq!(wait.advance_retry(&mut form, now, |_| unreachable!()), RetryUi::Retired);
        assert!(form.connection_error.is_some());
    }
}
