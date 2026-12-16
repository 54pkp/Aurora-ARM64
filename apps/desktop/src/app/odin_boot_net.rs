//! Only delay the initial saved online sign-in when the dedicated session
//! starts before a default route. Never retry an authentication or a dialog.
use std::{env, fs, io, time::{Duration, Instant}};

const CHECK: Duration = Duration::from_millis(250);
const LIMIT: Duration = Duration::from_secs(12);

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
}

impl Wait {
    pub(super) fn start(account: &str, owner: u64) -> Option<Self> {
        if owner == 0 || env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var_os("WAYLAND_DISPLAY").is_none_or(|s| s.is_empty())
            || ["AURORA_WAYLAND_PROBE", "AURORA_ISOLATED_PROBE", "AURORA_MENU_PROBE", "STEAMINRUST_PROXY"]
                .iter().any(|key| env::var_os(key).is_some())
            || env::args_os().any(|arg| arg == "--no-local" || arg == "--demo")
            || !fs::read_to_string("/proc/uptime").is_ok_and(|s| cold(&s))
            || !no_route()
        {
            return None;
        }
        Some(Self::new(account, owner, Instant::now()))
    }

    fn new(account: &str, owner: u64, now: Instant) -> Self {
        Self { account: account.to_owned(), owner, next: now + CHECK, deadline: now + LIMIT, seen_route: false }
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
    let form = &mut app.login;
    if !wait.owns(form) || app.state.phase != client::state::Phase::LoggedOut || app.state.steam_id != 0
    {
        return;
    }
    if app.exiting || app.confirm_exit || app.demo || ctx.input(|i| i.viewport().close_requested())
        || app.prefs.ask_account || app.prefs.wants_offline || app.prefs.auto_offline
        || app.prefs.auto_login.as_ref() != Some(&wait.account)
        || !app.saved.iter().any(|s| s.steam_id == wait.owner && s.account_name == wait.account)
    {
        form.signing_in = None;
        form.splash_offline_ready = false;
        ctx.request_repaint();
        return;
    }
    if app.resume.as_ref().is_some_and(|r| r.preparing() || r.has_pending()) {
        app.boot_net = Some(wait);
        return;
    }
    let now = Instant::now();
    if let Some(delay) = wait.check(now, no_route) {
        app.boot_net = Some(wait);
        ctx.request_repaint_after(delay);
        return;
    }
    // If a default route arrived before the deadline, DNS resolution can still
    // lag a few seconds behind NetworkManager; allow bounded auto-connect retries.
    // If the route wait itself timed out, do a single attempt without doubling delay.
    if now >= wait.deadline {
        app.client.send(client::Command::LoginSaved { account: wait.account });
    } else {
        app.client.auto_login_saved(wait.account);
    }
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
}
