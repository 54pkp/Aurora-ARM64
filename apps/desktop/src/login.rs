//! Sign-in, laid out like Steam's own sign-in window: a compact frameless
//! window, account name and password on the left, QR code on the right, an
//! account picker for saved logins, and a small splash while signing in.

use ui::widgets::EditMenu;
use i18n::t;
use crate::app::SteamApp;
use client::{Command, Guard, state::Phase};
use egui::{Align, Align2, Color32, CornerRadius, Key, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use ui::{Theme, icons, widgets as w};

/// Zeroize a transient secret string in place before releasing its buffer.
pub(crate) fn wipe_secret(secret: &mut String) {
    let mut bytes = std::mem::take(secret).into_bytes();
    bytes.fill(0);
    std::hint::black_box(bytes.as_slice());
}

fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Non-reversible fingerprint of a QR challenge URL so widget state never
/// stores the raw challenge string while still rejecting stale challenge reuse.
fn qr_url_hash(url: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.trim().hash(&mut hasher);
    hasher.finish()
}

/// Scrub JWT-shaped tokens and secret key-value fields from runtime error text
/// so passwords, guard blobs, or refresh/access tokens are never echoed.
pub(crate) fn sanitize_error_text(message: &str) -> String {
    const SECRET_PREFIXES: &[&str] = &[
        "authorization: bearer ",
        "authorization:",
        "steamloginsecure=",
        "refresh_token=",
        "access_token=",
        "twofactorcode=",
        "guard_data=",
        "guard_code=",
        "sessionid=",
        "password=",
        "passwd=",
        "secret=",
        "token=",
        "bearer ",
        "\"refresh_token\":",
        "\"access_token\":",
        "\"guard_data\":",
        "\"password\":",
        "\"secret\":",
        "\"token\":",
    ];

    let mut out = String::with_capacity(message.len());
    let mut i = 0;
    while i < message.len() {
        let rest = &message[i..];
        let prev_alpha = message[..i].chars().next_back().is_some_and(|c| c.is_ascii_alphabetic());

        // Redact JWT tokens (`eyJ<header>.<payload>.<sig>`).
        if !prev_alpha && rest.starts_with("eyJ") {
            let run_len = rest
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '=')))
                .map_or(rest.len(), |(idx, _)| idx);
            let candidate = &rest[..run_len];
            let mut parts = candidate.split('.');
            let is_jwt = matches!(
                (parts.next(), parts.next(), parts.next(), parts.next()),
                (Some(h), Some(p), Some(s), None) if h.len() >= 4 && p.len() >= 4 && s.len() >= 4
            );
            if is_jwt {
                out.push_str("[REDACTED]");
                i += run_len;
                continue;
            }
        }

        // Redact key-value, JSON, cookie, or bearer secrets.
        if !prev_alpha
            && let Some(prefix) = SECRET_PREFIXES.iter().copied().find(|p| starts_with_ignore_ascii_case(rest, p))
        {
            let after = &rest[prefix.len()..];
            let skip = after
                .char_indices()
                .find(|(_, c)| !matches!(c, ' ' | '\t' | '"' | '\''))
                .map_or(after.len(), |(idx, _)| idx);
            let val_slice = &after[skip..];
            let val_len = val_slice
                .char_indices()
                .find(|(_, c)| c.is_whitespace() || matches!(c, '&' | ';' | ',' | ')' | ']' | '}' | '"' | '\''))
                .map_or(val_slice.len(), |(idx, _)| idx);
            if val_len > 0 {
                out.push_str(&rest[..prefix.len() + skip]);
                out.push_str("[REDACTED]");
                i += prefix.len() + skip + val_len;
                continue;
            }
        }

        let Some(ch) = rest.chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn redact_known_secrets(message: &str, secrets: &[&str]) -> String {
    let mut out = sanitize_error_text(message);
    for secret in secrets {
        let trimmed = secret.trim();
        if trimmed.chars().count() >= 4 && out.contains(trimmed) {
            out = out.replace(trimmed, "[REDACTED]");
        }
    }
    out
}

/// Format only at display time. QR recovery and retry logic need the original error.
pub(crate) fn login_error_text(message: &str) -> String {
    let sanitized = sanitize_error_text(message);
    let message = sanitized.as_str();
    if let Some(account) = message.strip_prefix("No saved login for ") {
        return t!("No saved login for {account}", account = account);
    }
    if let Some(account) = message.strip_prefix("The saved sign-in for ")
        .and_then(|s| s.strip_suffix(" isn't available. Sign in with your password."))
    {
        return t!("The saved sign-in for {account} isn't available. Sign in with your password.", account = account);
    }
    match message.split_once(": ") {
        Some(("websocket", detail)) => t!("websocket: {detail}", detail = detail),
        Some(("http", detail)) => t!("http: {detail}", detail = detail),
        Some(("io", detail)) => t!("io: {detail}", detail = detail),
        Some(("bad message", detail)) => t!("bad message: {detail}", detail = detail),
        Some(("could not encrypt password", detail)) => t!("could not encrypt password: {detail}", detail = detail),
        _ => i18n::tr_dyn(message),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoginField {
    Account,
    Password,
    GuardCode,
}

/// Volatile only. The event pump keeps this across the successful form reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OfflineOnce {
    #[default]
    Normal,
    Picker,
    Starting,
    Cancelling,
    Active,
}

impl OfflineOnce {
    pub(crate) const fn protected(self) -> bool {
        matches!(self, Self::Starting | Self::Cancelling | Self::Active)
    }

    pub(crate) const fn after(self, event: &client::Event) -> Self {
        use client::Event;
        match (self, event) {
            (Self::Starting, Event::LoggedIn { .. }) => Self::Active,
            (Self::Starting | Self::Cancelling, Event::LoginFailed(_) | Event::LoginCancelled)
            | (Self::Cancelling, Event::LoggedOut { .. }) => Self::Picker,
            (Self::Active, Event::LoggedOut { .. } | Event::LoginFailed(_)) => Self::Normal,
            _ => self,
        }
    }
}

// LoginFailed currently carries display text only. Recognize specific engine
// messages for presentation, never echo transport details or infer permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QrFailure {
    Expired,
    Connection,
    FirstConnection,
    Other,
    Cancelled,
    Unreadable,
}

pub(crate) fn qr_failure(message: Option<&str>, has_saved: bool) -> QrFailure {
    let text = message.unwrap_or_default();
    // EResult::describe can append an optional parenthesized detail.
    let reason = text.split_once(" (").map_or(text, |(reason, _)| reason);
    if reason == "Login cancelled" {
        QrFailure::Cancelled
    } else if reason == "The login session expired, try again" {
        QrFailure::Expired
    } else if matches!(reason, "request timed out" | "disconnected from Steam"
        | "no Steam servers available" | "Steam is temporarily unavailable" | "Server busy, try again")
        || ["websocket: ", "http: ", "io: "].iter().any(|prefix| text.starts_with(prefix))
    {
        if has_saved { QrFailure::Connection } else { QrFailure::FirstConnection }
    } else {
        QrFailure::Other
    }
}

impl QrFailure {
    pub(crate) fn labels(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Expired => (t!("This code has expired"), None),
            Self::FirstConnection => (t!("Connection error"), Some(t!("Offline mode needs one online sign-in on this PC first."))),
            Self::Connection => (t!("Connection error"), Some(t!("Aurora can't reach the Steam servers right now."))),
            Self::Cancelled => (t!("Login cancelled"), None),
            Self::Unreadable => (t!("Unable to display the QR code."), None),
            Self::Other => (t!("Something went wrong"), None),
        }
    }
}

/// Store only the current raster in the form. The challenge string already
/// belongs to the client phase and must not be copied into widget state.
#[derive(Default)]
pub(crate) enum LoginQr {
    #[default]
    Idle,
    Waiting,
    Ready { dark: Vec<bool>, width: usize },
    // A local rendering failure leaves the engine polling; Back must cancel it.
    Unreadable,
    Failed(QrFailure),
}

impl LoginQr {
    fn active(&self) -> bool {
        matches!(self, Self::Waiting | Self::Ready { .. } | Self::Unreadable)
    }

    pub(crate) fn visible(&self, phase: &Phase) -> bool {
        matches!((self, phase), (Self::Ready { .. }, Phase::Qr(_)))
    }

    pub(crate) fn failure(&self) -> Option<QrFailure> {
        match self {
            Self::Failed(reason) => Some(*reason),
            Self::Unreadable => Some(QrFailure::Unreadable),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryNotice {
    QueueRejected,
    CacheUnavailable,
    AccountChanged,
}

impl RecoveryNotice {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::QueueRejected => t!("Could not start sign-in. Try again."),
            Self::CacheUnavailable => t!("Offline sign-in is no longer available."),
            Self::AccountChanged => t!("The selected account has changed."),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryIntent {
    Retry,
    Offline,
    OneTimeOffline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryPhase {
    Queued,
    Connecting,
    OfflineLink,
}

fn next_recovery_visit() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
pub struct LoginForm {
    pub account: String,
    pub password: String,
    pub code: String,
    /// Show the sign-in form even when saved accounts exist.
    pub adding: bool,
    /// A password login is in flight.
    pub(crate) submitted: bool,
    /// The last failure came from a password attempt (show its error even after
    /// the background QR refresh clears `state.last_error`).
    pub(crate) password_error: Option<String>,
    pub(crate) qr: LoginQr,
    /// Saved account being signed in (for the splash).
    pub signing_in: Option<String>,
    /// Covers both a one-time choice and ordinary offline recovery. This
    /// affects the pending UI only, never the stored offline preference.
    pub(crate) loading_offline: bool,
    /// Cached offline snapshot exists for the saved account currently on the splash.
    pub(crate) splash_offline_ready: bool,
    /// A saved login couldn't reach Steam ("Connection error").
    pub connection_error: Option<crate::offline_ui::ConnectionError>,
    pub(crate) recovery_notice: Option<RecoveryNotice>,
    /// Account-screen copy derived from admitted events, never raw diagnostics.
    pub(crate) sign_in_notice: Option<crate::offline_ui::SignInNotice>,
    // A new error with identical text is still a different visit. IDs also
    // scope A/touch widgets, so an old press cannot land on the new card.
    recovery_visit: u64,
    splash_recovery_visit: u64,
    recovery_phase: Option<RecoveryPhase>,
    recovery_retired: bool,
    // UI presentation identity only; never a credential or an actor nonce.
    // A replacement form cannot inherit the previous form's focus/input.
    input_visit: u64,
    /// A manually selected retry must surface its next failure, not silently undo the choice.
    pub(crate) manual_connection_retry: bool,
    /// Which field receives desktop OSK / Big Picture login text input.
    pub(crate) osk_field: Option<LoginField>,
    /// `None` follows `app.has_touchscreen()`; `Some(b)` is an explicit user toggle.
    pub(crate) osk_manual: Option<bool>,
    pub(crate) osk: crate::bigpicture::login::OskState,
    pub(crate) show_password: bool,
    pub(crate) bp_osk_open: bool,
    /// CancelLogin is serialized with the next command. Do not reuse its
    /// untagged replies for a new selection until the engine acknowledges it.
    pub(crate) cancelling: bool,
    pub(crate) offline_once: OfflineOnce,
    // Owner of the pending saved request, then the focus to restore on failure.
    pub(crate) saved_focus: Option<u64>,
    /// Top visible row in the Big Picture account picker (not an account identity).
    pub(crate) saved_first_row: usize,
    offline_link: bool,
    pub(crate) bp_forget_confirm: Option<(String, u64, f64)>,
    /// User unchecked "Remember me": persist zero credentials or offline cache for this sign-in.
    pub(crate) forget_after_login: bool,
    /// Non-reversible fingerprint of the currently displayed QR challenge URL.
    last_qr_hash: Option<u64>,
    /// Fingerprint of an expired/cancelled QR challenge that must not be reused on refresh.
    retired_qr_hash: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberAction {
    None,
    PurgeAndMarkEphemeral,
    MarkPersistent,
}

impl LoginForm {
    pub(crate) fn ui_input_visit(&mut self) -> u64 {
        if self.input_visit == 0 { self.input_visit = next_recovery_visit(); }
        self.input_visit
    }

    pub(crate) fn retire_ui_input(&mut self) {
        self.input_visit = 0;
    }

    /// UI-side single-flight admission; the Connecting event is asynchronous
    /// and can arrive after the form already surrendered its password.
    /// QR polling still permits deliberate password entry and switching.
    pub(crate) fn password_form_editable(&self) -> bool {
        !self.submitted && !self.cancelling && !self.loading_offline
            && self.signing_in.is_none() && self.connection_error.is_none()
            && self.offline_once == OfflineOnce::Normal
    }

    pub(crate) fn remember_me(&self) -> bool {
        !self.forget_after_login
    }

    pub(crate) fn set_remember_me(&mut self, remember: bool) {
        self.forget_after_login = !remember;
    }

    pub(crate) fn toggle_remember_me(&mut self) {
        self.forget_after_login = !self.forget_after_login;
    }

    pub(crate) fn set_splash_offline_ready(&mut self, ready: bool) {
        self.splash_offline_ready = ready && !self.loading_offline && self.signing_in.is_some();
    }

    pub(crate) fn remember_action_for(&self, event: &client::Event) -> RememberAction {
        let client::Event::LoggedIn { steam_id, .. } = event else {
            return RememberAction::None;
        };
        if *steam_id == 0 {
            return RememberAction::None;
        }
        if self.forget_after_login && self.signing_in.is_none() {
            RememberAction::PurgeAndMarkEphemeral
        } else if self.submitted || self.qr.active() || self.signing_in.is_some() {
            RememberAction::MarkPersistent
        } else {
            RememberAction::None
        }
    }

    /// Called before any state, extension, preference or toast sees the event.
    /// The engine sends LoginCancelled before authentication or LoggedOut
    /// if login won the race. Neither path should open the previous account.
    pub(crate) fn admit_event(&mut self, event: &client::Event) -> bool {
        // A Logout receipt can also acknowledge CancelLogin after the engine
        // reached its session loop. That is not a clean logout: preserve the
        // caller's picker, remember choice and cancellation fence.
        let clean_logout = !self.cancelling
            && matches!(self.offline_once, OfflineOnce::Normal | OfflineOnce::Active)
            && matches!(event, client::Event::LoggedOut { reason } if reason == "Logged out");
        if !self.admit_recovery_event(event) || !self.admit_event_core(event) {
            return false;
        }
        let action = self.remember_action_for(event);
        if matches!(
            event,
            client::Event::LoggedIn { .. } | client::Event::LoginCancelled | client::Event::LoggedOut { .. }
        ) {
            wipe_secret(&mut self.password);
            wipe_secret(&mut self.code);
            self.retire_ui_input();
        }
        if clean_logout {
            let retired = self.last_qr_hash.take().or(self.retired_qr_hash);
            // Keep the one-time session marker until the event pump retires it
            // after processing preferences. Keep only non-secret UI choice
            // and the old challenge fingerprint; no old sign-in may persist.
            *self = Self {
                offline_once: self.offline_once,
                osk_manual: self.osk_manual,
                retired_qr_hash: retired,
                ..Default::default()
            };
        }
        #[cfg(not(test))]
        if let client::Event::LoggedIn { steam_id, account } = event {
            match action {
                RememberAction::PurgeAndMarkEphemeral => {
                    client::offline::mark_ephemeral(*steam_id);
                    client::store::remove(account);
                    let _ = client::offline::purge_account(*steam_id);
                }
                RememberAction::MarkPersistent => {
                    client::offline::clear_ephemeral(*steam_id);
                }
                RememberAction::None => {}
            }
        }
        #[cfg(test)]
        let _ = action;
        true
    }

    // The actor mailbox sends Connecting before a started command's output,
    // then Link(Offline) before an offline LoggedIn. Cache/credential lookup
    // can fail before Connecting. The actor's events carry no attempt nonce;
    // this fence uses actual FIFO boundaries, not a fabricated receipt.
    fn admit_recovery_event(&mut self, event: &client::Event) -> bool {
        use client::Event;
        if self.cancelling {
            return true;
        }
        let Some(phase) = self.recovery_phase else {
            if self.connection_error.is_some() || self.recovery_retired {
                return !matches!(event, Event::Connecting | Event::LoggedIn { .. }
                    | Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::Link(_));
            }
            return true;
        };
        match event {
            Event::Connecting if phase == RecoveryPhase::Queued => {
                self.recovery_phase = Some(RecoveryPhase::Connecting);
                true
            }
            Event::Connecting => false,
            Event::Link(client::Link::Offline) if self.loading_offline && phase == RecoveryPhase::Connecting => {
                self.recovery_phase = Some(RecoveryPhase::OfflineLink);
                true
            }
            Event::Link(_) if phase == RecoveryPhase::Queued || self.loading_offline => false,
            Event::LoggedIn { steam_id, account } => {
                self.saved_focus == Some(*steam_id)
                    && self.awaiting_saved(account)
                    && if self.loading_offline {
                        phase == RecoveryPhase::OfflineLink
                    } else {
                        phase == RecoveryPhase::Connecting
                    }
            }
            Event::ConnectionError { account, .. } => phase == RecoveryPhase::Connecting
                && !self.loading_offline && self.awaiting_saved(account),
            Event::LoginFailed(msg) if phase == RecoveryPhase::Queued => {
                let owner = msg.strip_prefix("No saved login for ").or_else(|| {
                    msg.strip_prefix("The saved sign-in for ")
                        .and_then(|s| s.strip_suffix(" isn't available. Sign in with your password."))
                });
                owner.is_some_and(|account| self.awaiting_saved(account))
            }
            Event::LoggedOut { .. } if phase == RecoveryPhase::Queued => false,
            _ => true,
        }
    }

    fn admit_event_core(&mut self, event: &client::Event) -> bool {
        use client::Event;
        if self.cancelling || matches!(self.offline_once, OfflineOnce::Picker | OfflineOnce::Starting) {
            // Local file operations can finish independently of sign-in.
            if matches!(event, Event::MoveProgress { .. } | Event::MoveFinished { .. }
                | Event::VerifyFinished { .. } | Event::BackupProgress { .. }
                | Event::BackupFinished { .. } | Event::RestoreProgress { .. }
                | Event::RestoreFinished { .. })
            {
                return true;
            }
            if self.cancelling {
                if matches!(event, Event::LoginCancelled | Event::LoggedOut { .. }) {
                    self.cancelling = false;
                    return true;
                }
                return false;
            }
            if self.offline_picker() {
                // No login has been selected yet. A stale success here would
                // otherwise be treated as a fresh sign-in with no saved target.
                return false;
            }
            // StartOffline cannot send QR, Guard, an online connection error
            // or another account's payload before the matching LoggedIn.
            return match event {
                Event::LoggedIn { steam_id, account } => {
                    self.offline_link && self.saved_focus == Some(*steam_id) && self.awaiting_saved(account)
                }
                Event::Link(client::Link::Offline) => {
                    self.offline_link = true;
                    true
                }
                Event::Connecting | Event::LoginFailed(_) => true,
                _ => false,
            };
        }
        match event {
            Event::LoginCancelled => false,
            // Only an active QR session may accept challenge updates; a stale QR
            // challenge must never overwrite an in-flight password submission or
            // reuse an expired/cancelled challenge after refresh.
            Event::QrChallenge { url } => {
                let eligible = self.qr.active()
                    && !self.submitted
                    && self.signing_in.is_none()
                    && self.connection_error.is_none();
                if !eligible {
                    return false;
                }
                let trimmed = url.trim();
                if !trimmed.is_empty() && self.retired_qr_hash == Some(qr_url_hash(trimmed)) {
                    return false;
                }
                true
            }
            // Auto-login, Retry and remembered offline mode use the regular
            // saved path. Check those results before State::apply too.
            Event::LoggedIn { steam_id, account } if self.signing_in.is_some() => {
                self.awaiting_saved(account) && self.saved_focus.is_none_or(|owner| owner == *steam_id)
            }
            Event::ConnectionError { account, .. } => !self.loading_offline && self.awaiting_saved(account),
            _ => true,
        }
    }

    pub(crate) fn offline_picker(&self) -> bool {
        self.offline_once == OfflineOnce::Picker
    }

    pub(crate) fn toggle_offline(&mut self) {
        if self.cancelling || self.signing_in.is_some() || self.offline_once.protected() {
            return;
        }
        self.bp_forget_confirm = None;
        self.recovery_notice = None;
        self.retire_ui_input();
        self.offline_once = if self.offline_picker() { OfflineOnce::Normal } else { OfflineOnce::Picker };
    }

    fn prepare_saved(&self, account: String, previous: Option<&str>, wants_offline: bool) -> Option<Command> {
        if self.cancelling || self.signing_in.is_some() || self.offline_once.protected()
            || self.connection_error.is_some()
        {
            return None;
        }
        if self.offline_picker() {
            Some(Command::StartOffline { account })
        } else {
            Some(saved_login(account, previous, wants_offline))
        }
    }

    fn commit_saved(&mut self, account: String, owner: u64, loading_offline: bool) {
        wipe_secret(&mut self.password);
        wipe_secret(&mut self.code);
        self.retire_ui_input();
        self.password_error = None;
        self.sign_in_notice = None;
        self.show_password = false;
        self.bp_osk_open = false;
        self.osk_field = None;
        self.osk = Default::default();
        self.forget_after_login = false;
        self.manual_connection_retry = false;
        self.recovery_retired = false;
        self.recovery_notice = None;
        self.bp_forget_confirm = None;
        self.signing_in = Some(account);
        self.submitted = true;
        self.saved_focus = Some(owner);
        if self.offline_picker() {
            self.offline_link = false;
            self.offline_once = OfflineOnce::Starting;
        }
        self.loading_offline = loading_offline;
        self.splash_offline_ready = false;
        self.splash_recovery_visit = 0;
    }

    #[cfg(test)]
    pub(crate) fn begin_saved(&mut self, account: String, owner: u64, previous: Option<&str>, wants_offline: bool) -> Option<Command> {
        let cmd = self.prepare_saved(account.clone(), previous, wants_offline)?;
        self.commit_saved(account, owner, matches!(&cmd, Command::StartOffline { .. }));
        Some(cmd)
    }

    fn accept_saved_pick(&mut self, account: String, owner: u64, previous: Option<&str>, wants_offline: bool,
        cache_ready: impl FnOnce(u64, &str) -> bool, admit: impl FnOnce(Command) -> bool) -> bool {
        let Some(cmd) = self.prepare_saved(account.clone(), previous, wants_offline) else { return false };
        let offline = matches!(&cmd, Command::StartOffline { .. });
        if offline && !cache_ready(owner, &account) {
            self.recovery_notice = Some(RecoveryNotice::CacheUnavailable);
            self.saved_focus = Some(owner);
            return false;
        }
        if !admit(cmd) {
            self.recovery_notice = Some(RecoveryNotice::QueueRejected);
            self.saved_focus = Some(owner);
            return false;
        }
        self.commit_saved(account, owner, offline);
        self.recovery_phase = Some(RecoveryPhase::Queued);
        true
    }

    /// Only the unattended, matching saved-account attempt may take this one-time shortcut.
    pub(crate) fn can_boot_offline(&self, standalone: bool, account: &str,
        preferred: Option<&str>, engine_ready: bool) -> bool {
        standalone && engine_ready && !self.submitted && !self.manual_connection_retry
            && self.awaiting_saved(account)
            && preferred.is_some_and(|p| p.eq_ignore_ascii_case(account))
            && self.can_start_offline_now()
    }

    pub(crate) fn can_start_offline_now(&self) -> bool {
        !self.cancelling
            && !self.loading_offline
            && self.offline_once == OfflineOnce::Normal
            && self.splash_offline_ready
            && self.signing_in.is_some()
            && self.saved_focus.is_some_and(|id| id != 0)
    }

    pub(crate) fn connection_visit(&mut self) -> Option<u64> {
        self.connection_error.as_ref()?;
        if self.recovery_visit == 0 {
            self.recovery_visit = next_recovery_visit();
        }
        Some(self.recovery_visit)
    }

    pub(crate) fn splash_recovery_visit(&mut self) -> u64 {
        if self.splash_recovery_visit == 0 {
            self.splash_recovery_visit = next_recovery_visit();
        }
        self.splash_recovery_visit
    }

    pub(crate) fn owns_connection_visit(&self, visit: u64) -> bool {
        visit != 0 && self.recovery_visit == visit && self.connection_error.is_some()
    }

    pub(crate) fn retire_recovery_card(&mut self) {
        self.retire_ui_input();
        self.recovery_visit = 0;
        self.splash_recovery_visit = 0;
        self.connection_error = None;
        self.recovery_notice = None;
        self.recovery_phase = None;
    }

    pub(crate) fn finish_failed_recovery(&mut self, card: crate::offline_ui::ConnectionError) {
        self.retire_recovery_card();
        self.signing_in = None;
        self.loading_offline = false;
        self.splash_offline_ready = false;
        self.offline_link = false;
        self.connection_error = Some(card);
    }

    pub(crate) fn back_from_recovery(&mut self) {
        self.retire_recovery_card();
        self.recovery_retired = true;
        self.submitted = false;
        self.manual_connection_retry = false;
        self.loading_offline = false;
        self.splash_offline_ready = false;
        self.password_error = None;
        wipe_secret(&mut self.password);
        wipe_secret(&mut self.code);
    }

    /// Commit the pending form only after the real mailbox accepted the command.
    pub(crate) fn enqueue_recovery(&mut self, account: String, owner: u64, intent: RecoveryIntent,
        admit: impl FnOnce(Command) -> bool) -> bool {
        if self.cancelling || self.offline_once.protected() || owner == 0 || account.is_empty() {
            return false;
        }
        let cmd = if intent == RecoveryIntent::Retry {
            Command::LoginSaved { account: account.clone() }
        } else {
            Command::StartOffline { account: account.clone() }
        };
        if !admit(cmd) {
            self.recovery_notice = Some(RecoveryNotice::QueueRejected);
            return false;
        }
        self.retire_recovery_card();
        self.recovery_retired = false;
        self.recovery_phase = Some(RecoveryPhase::Queued);
        self.saved_focus = Some(owner);
        self.manual_connection_retry = intent == RecoveryIntent::Retry;
        self.loading_offline = intent != RecoveryIntent::Retry;
        if self.loading_offline {
            self.splash_offline_ready = false;
        }
        self.offline_link = false;
        if intent == RecoveryIntent::OneTimeOffline {
            self.submitted = true;
            self.offline_once = OfflineOnce::Starting;
            wipe_secret(&mut self.password);
            wipe_secret(&mut self.code);
        }
        self.signing_in = Some(account);
        true
    }

    pub(crate) fn start_offline_now(&mut self, admit: impl FnOnce(Command) -> bool) -> bool {
        if !self.can_start_offline_now() {
            return false;
        }
        let (Some(account), Some(owner)) = (self.signing_in.clone(), self.saved_focus) else {
            return false;
        };
        self.enqueue_recovery(account, owner, RecoveryIntent::OneTimeOffline, admit)
    }

    pub(crate) fn awaiting_saved(&self, account: &str) -> bool {
        self.signing_in.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(account))
    }

    pub(crate) fn cancel_login(&mut self) -> Command {
        wipe_secret(&mut self.password);
        wipe_secret(&mut self.code);
        let retired = self.last_qr_hash.take().or(self.retired_qr_hash);
        // Do not immediately request another QR challenge after cancelling Guard.
        *self = Self {
            account: std::mem::take(&mut self.account),
            adding: self.adding,
            cancelling: true,
            saved_focus: self.saved_focus,
            osk_manual: self.osk_manual,
            forget_after_login: self.forget_after_login,
            offline_once: if self.offline_once.protected() { OfflineOnce::Cancelling } else { OfflineOnce::Normal },
            qr: if self.signing_in.is_none() { LoginQr::Failed(QrFailure::Cancelled) } else { LoginQr::Idle },
            retired_qr_hash: retired,
            ..Default::default()
        };
        Command::CancelLogin
    }

    pub(crate) fn back_to_saved(&mut self) -> Option<Command> {
        if self.cancelling {
            return None;
        }
        let pending = self.qr.active() || self.submitted;
        let retired = self.last_qr_hash.take().or(self.retired_qr_hash);
        wipe_secret(&mut self.password);
        wipe_secret(&mut self.code);
        *self = Self { cancelling: pending, retired_qr_hash: retired, ..Default::default() };
        pending.then_some(Command::CancelLogin)
    }

    pub(crate) fn request_qr(&mut self, phase: &Phase, retry: bool) -> Option<Command> {
        if self.cancelling || self.submitted || self.signing_in.is_some()
            || self.connection_error.is_some() || self.offline_once != OfflineOnce::Normal
        {
            return None;
        }
        match (&self.qr, phase, retry) {
            (LoginQr::Idle, Phase::LoggedOut, false)
            | (LoginQr::Failed(_), Phase::Qr(_) | Phase::LoggedOut, true)
            | (LoginQr::Unreadable, Phase::Qr(_) | Phase::LoggedOut, true) => {
                self.recovery_retired = false;
                self.recovery_notice = None;
                // A deliberate QR refresh replaces the currently painted
                // action. Ordinary background first entry does not steal focus.
                if retry { self.retire_ui_input(); }
                self.qr = LoginQr::Waiting;
                Some(Command::LoginQr)
            }
            _ => None,
        }
    }

    pub(crate) fn receive_qr(&mut self, url: &str) {
        // The event pump has already checked that this form owns the challenge.
        let trimmed = url.trim();
        self.qr = if trimmed.is_empty() {
            self.last_qr_hash = None;
            LoginQr::Unreadable
        } else if let Ok(code) = qrcode::QrCode::new(url.as_bytes()) {
            let hash = qr_url_hash(trimmed);
            self.last_qr_hash = Some(hash);
            if self.retired_qr_hash != Some(hash) {
                self.retired_qr_hash = None;
            }
            let width = code.width();
            let dark = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
            LoginQr::Ready { dark, width }
        } else {
            self.last_qr_hash = None;
            LoginQr::Unreadable
        };
    }

    pub fn on_failed(&mut self, msg: &str, has_saved: bool) {
        let offline_unavailable = self.loading_offline
            && client::offline::OfflineUnavailable::is_startup_reason(msg);
        let redacted = redact_known_secrets(msg, &[&self.password, &self.code]);
        wipe_secret(&mut self.code);
        if self.submitted || self.signing_in.is_some() || self.offline_once.protected() {
            wipe_secret(&mut self.password);
        }
        self.qr = LoginQr::Idle;
        if self.offline_once.protected() {
            self.offline_once = OfflineOnce::Picker;
        } else if self.submitted {
            self.password_error = Some(redacted);
        } else {
            if let Some(hash) = self.last_qr_hash.take() {
                self.retired_qr_hash = Some(hash);
            }
            self.qr = LoginQr::Failed(qr_failure(Some(msg), has_saved));
        }
        self.submitted = false;
        self.retire_recovery_card();
        if offline_unavailable {
            // Keep the original picker/account and existing admission gates.
            // A cache denial is not a bad password or a temporary network error.
            self.recovery_notice = Some(RecoveryNotice::CacheUnavailable);
            self.sign_in_notice = Some(crate::offline_ui::SignInNotice::OfflineUnavailable);
            self.password_error = None;
        }
        self.signing_in = None;
        self.loading_offline = false;
        self.splash_offline_ready = false;
        self.show_password = false;
        self.bp_osk_open = false;
        self.osk = Default::default();
    }

    pub(crate) fn open_add_account(&mut self) {
        wipe_secret(&mut self.password);
        wipe_secret(&mut self.code);
        // A failed saved sign-in must not leave a QR failure or password error
        // on a newly opened form.
        *self = Self {
            adding: true,
            recovery_retired: self.recovery_retired,
            osk_manual: self.osk_manual,
            osk_field: Some(LoginField::Account),
            ..Default::default()
        };
    }

    pub(crate) fn submit_password(&mut self) -> Command {
        self.retire_ui_input();
        self.bp_osk_open = false;
        self.osk = Default::default();
        if let Some(hash) = self.last_qr_hash.take() {
            self.retired_qr_hash = Some(hash);
        }
        self.recovery_retired = false;
        self.recovery_notice = None;
        self.qr = LoginQr::Idle;
        self.submitted = true;
        self.password_error = None;
        self.show_password = false;
        Command::LoginPassword {
            account: self.account.trim().to_string(),
            password: std::mem::take(&mut self.password),
        }
    }
}

// Asking which account to use should not force the previous offline user
// online. A different account never inherits that user's offline choice.
pub(crate) fn saved_login(account: String, previous: Option<&str>, wants_offline: bool) -> Command {
    if wants_offline && previous.is_some_and(|name| name.eq_ignore_ascii_case(&account)) {
        Command::StartOffline { account }
    } else {
        Command::LoginSaved { account }
    }
}

/// The saved-account picker can choose a different owner. Its current tile
/// must still resolve to the same unique saved account, not a previous focus.
pub(crate) fn queue_saved_pick(app: &mut SteamApp, account: String, owner: u64) -> bool {
    if app.demo || app.state.phase == Phase::LoggedIn || owner == 0 {
        return false;
    }
    let mut matching = app.saved.iter().filter(|a| a.account_name.eq_ignore_ascii_case(&account));
    if !matching.next().is_some_and(|a| a.steam_id == owner) || matching.next().is_some() {
        app.login.recovery_notice = Some(RecoveryNotice::AccountChanged);
        return false;
    }
    let client = &app.client;
    let ready = |owner, account: &str| client::offline::inspect_account_for(owner, account).is_ok();
    if !app.login.accept_saved_pick(account.clone(), owner, app.prefs.auto_login.as_deref(),
        app.prefs.wants_offline, ready, |cmd| client.try_login_recovery(cmd))
    {
        return false;
    }
    let offline_ready = !app.login.loading_offline && ready(owner, &account);
    app.login.set_splash_offline_ready(offline_ready);
    app.state.last_error = None;
    true
}

/// Which window the sign-in needs: the small splash or the sign-in window.
pub fn wants_splash(app: &SteamApp) -> bool {
    app.login.cancelling
        || (!matches!(app.state.phase, Phase::Guard(_)) && app.login.signing_in.is_some())
        || (app.state.phase == Phase::Connecting && !shows_form(app))
}

pub(crate) fn shows_form(app: &SteamApp) -> bool {
    !app.login.cancelling && app.login.signing_in.is_none()
        && app.login.offline_once == OfflineOnce::Normal && (app.saved.is_empty() || app.login.adding)
}

pub(crate) fn desktop_osk_visible(app: &SteamApp) -> bool {
    app.login.osk_manual.unwrap_or_else(|| app.has_touchscreen())
}

fn wants_tall_window_parts(
    splash: bool,
    ask_language: bool,
    has_connection_error: bool,
    shows_form: bool,
    is_guard: bool,
    osk_visible: bool,
) -> bool {
    !splash && !ask_language && !has_connection_error && (shows_form || is_guard) && osk_visible
}

/// Whether the desktop sign-in window needs extra height for the docked OSK.
pub fn wants_tall_window(app: &SteamApp) -> bool {
    wants_tall_window_parts(
        wants_splash(app),
        app.ask_language.is_some(),
        app.login.connection_error.is_some(),
        shows_form(app),
        matches!(app.state.phase, Phase::Guard(_)),
        desktop_osk_visible(app),
    )
}

const BAR: f32 = 34.0;

// A held Escape must not walk through multiple pages. Leave shortcuts,
// popup dismissal and IME composition to their respective owners.
fn desktop_back_pressed(events: &[egui::Event]) -> bool {
    !events.iter().any(|e| matches!(e, egui::Event::Ime(_) | egui::Event::WindowFocused(false)))
        && events.iter().any(|e| matches!(e, egui::Event::Key {
            key: Key::Escape, pressed: true, repeat: false, modifiers, ..
        } if modifiers.is_none()))
}

pub fn show(app: &mut SteamApp, ui: &mut Ui) {
    let t = app.prefs.theme.clone();
    let show_form = shows_form(app);
    let phase = app.state.phase.clone();
    // Match Big Picture's B priority before any form, QR or Guard submission.
    if app.ask_language.is_none() && !app.login.cancelling
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.memory(|m| m.top_modal_layer().is_none())
        && ui.input(|i| i.focused && desktop_back_pressed(&i.events))
    {
        let handled = if matches!(phase, Phase::Guard(_)) {
            app.client.send(app.login.cancel_login());
            true
        } else if app.login.connection_error.is_some() {
            crate::offline_ui::dismiss_connection(app);
            true
        } else if wants_splash(app) {
            app.client.send(app.login.cancel_login());
            true
        } else if app.login.offline_picker() {
            app.login.toggle_offline();
            true
        } else if show_form && !app.saved.is_empty() {
            if let Some(cmd) = app.login.back_to_saved() {
                app.client.send(cmd);
            }
            true
        } else if show_form && app.login.submitted {
            app.client.send(app.login.cancel_login());
            true
        } else {
            false
        };
        if handled {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
            app.state.last_error = None;
            ui.ctx().request_repaint();
            return;
        }
    }
    if show_form && app.ask_language.is_none() && app.login.connection_error.is_none()
        && let Some(cmd) = app.login.request_qr(&phase, false)
    {
        app.client.send(cmd);
    }
    egui::CentralPanel::default().frame(egui::Frame::new().fill(t.bg)).show(ui, |ui| {
        let full = ui.max_rect();
        background(ui, &t, full);

        // Title strip: drag to move, minimize and close.
        let bar = Rect::from_min_size(full.min, vec2(full.width(), BAR));
        crate::chrome::drag_area(ui, bar, false);
        let mut strip = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)));
        strip.add_space(12.0);
        w::logo(&mut strip, &t, 16.0);
        strip.add_space(2.0);
        strip.label(w::text_semibold(i18n::BRAND, 12.5, t.text_dim));
        strip.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            crate::chrome::window_buttons(ui, &t, BAR, false);
        });

        let splash = wants_splash(app) && app.ask_language.is_none();
        let pad = if splash { 24.0 } else { 44.0 };
        let body = Rect::from_min_max(pos2(full.left() + pad, bar.bottom() + 14.0), pos2(full.right() - pad, full.bottom() - 30.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
        match phase {
            _ if app.ask_language.is_some() => language(app, &mut c, &t),
            _ if app.login.cancelling => {
                c.centered_and_justified(|ui| ui.label(w::text(t!("Cancelling sign-in…"), 15.0, t.text_dim)));
            }
            Phase::Guard(guards) => {
                // Guard can offer confirmation and a code together. The fixed
                // desktop window must also fit retries, Cancel and the OSK.
                egui::ScrollArea::vertical().id_salt("login-guard").auto_shrink([false, false])
                    .show(&mut c, |ui| guard(app, ui, &t, &guards));
            }
            _ if app.login.connection_error.is_some() => {
                if let Some(err) = app.login.connection_error.clone() {
                    crate::offline_ui::connection_error(app, &mut c, &t, &err);
                }
            }
            _ if splash => signing_in(app, &mut c, &t),
            _ if !show_form => saved(app, &mut c, &t),
            _ => form_and_qr(app, &mut c, &t, &phase),
        }
        if !splash {
            ui.painter().text(pos2(full.center().x, full.bottom() - 16.0), Align2::CENTER_CENTER, t!("Not affiliated with Valve."), w::font(11.0), t.text_faint);
        }
    });
}

/// First launch: pick the interface language before anything else. The
/// system's language is picked already; Settings › Interface changes it later.
fn language(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let Some(mut pick) = app.ask_language else { return };
    ui.add_space(6.0);
    ui.label(w::text_bold(t!("Welcome to {brand}", brand = i18n::BRAND), 22.0, t.text));
    ui.label(w::text(t!("Choose your language. You can change it later in Settings."), 13.0, t.text_dim));
    ui.add_space(14.0);
    let width = ui.available_width();
    for lang in i18n::Lang::ALL {
        let on = pick == lang;
        if w::wide_chip(ui, t, lang.native_name(), on, width).clicked() {
            pick = lang;
            // Show the screen in it right away.
            i18n::set_language(lang);
        }
        ui.add_space(6.0);
    }
    app.ask_language = Some(pick);
    ui.add_space(8.0);
    let go = w::button(ui, t, Some(icons::ARROW_RIGHT), t!("Continue"), w::Kind::Primary, w::Size::Md).clicked();
    if go || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        i18n::set_language(pick);
        app.prefs.language = Some(pick.code().to_string());
        app.prefs.language_asked = true;
        app.ask_language = None;
    }
}

/// A simple top-to-bottom gradient: a hint of the accent color fading into
/// the background.
fn background(ui: &Ui, t: &Theme, rect: Rect) {
    w::gradient(ui.painter(), rect, w::mix(t.bg, t.accent, 0.16), t.bg, false);
}

/// Small splash while a saved account signs in.
fn signing_in(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let who = app.login.signing_in.clone().and_then(|a| app.saved.iter().find(|s| s.account_name == a).cloned());
    ui.vertical_centered(|ui| {
        ui.add_space(8.0);
        match &who {
            Some(acc) => {
                if app.login.loading_offline {
                    w::logo(ui, t, 56.0);
                } else {
                    w::avatar(ui, t, &model::art::avatar(acc.avatar_hash.as_deref()), 56.0, None);
                }
                ui.add_space(8.0);
                let name = if acc.persona_name.is_empty() { &acc.account_name } else { &acc.persona_name };
                ui.add(egui::Label::new(w::text_semibold(t!("Signing in as {name}", name = name), 15.0, t.text)).truncate());
            }
            None => {
                w::logo(ui, t, 48.0);
                ui.add_space(8.0);
                ui.label(w::text_semibold(t!("Signing in…"), 15.0, t.text));
            }
        }
        ui.add_space(14.0);
        // Indeterminate progress bar.
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().min(260.0), 4.0), Sense::hover());
        ui.painter().rect_filled(r, CornerRadius::same(2), t.raised);
        let k = (ui.input(|i| i.time) * 0.8).fract() as f32;
        let seg = r.width() * 0.35;
        let x0 = r.left() - seg + (r.width() + seg) * k;
        let bar = Rect::from_min_max(pos2(x0.max(r.left()), r.top()), pos2((x0 + seg).min(r.right()), r.bottom()));
        ui.painter().rect_filled(bar, CornerRadius::same(2), t.accent);
        ui.ctx().request_repaint();
        ui.add_space(12.0);
        if app.login.can_start_offline_now() {
            let visit = app.login.splash_recovery_visit();
            let pressed = ui.push_id(("splash-offline", visit), |ui| {
                ui.link(w::text(t!("Start in offline mode"), 12.5, t.accent)).clicked()
            }).inner;
            if pressed {
                crate::offline_ui::choose_splash_offline(app);
                ui.ctx().request_repaint();
            }
            ui.add_space(4.0);
        }
        if let Some(notice) = app.login.recovery_notice {
            ui.add(egui::Label::new(w::text(notice.label(), 12.5, t.text_dim)).wrap());
        }
        if ui.link(w::text(t!("Cancel"), 12.5, t.text_dim)).clicked() {
            app.client.send(app.login.cancel_login());
        }
    });
}

// A focused tile can receive Enter while a different tile is clicked.
// Only a single, unambiguous action may leave the picker this frame.
pub(crate) enum SavedPick {
    Login(String, u64),
    Forget(String, u64),
    Add,
}

impl SavedPick {
    // The store indexes by name, but the UI restores focus by Steam ID.
    // Reject a stale pair or an ambiguous row in either direction.
    pub(crate) fn owns_row<'a>(&self, rows: impl IntoIterator<Item = (&'a str, u64)>) -> bool {
        let (Self::Login(name, owner) | Self::Forget(name, owner)) = self else { return true };
        let mut matching = rows.into_iter().filter(|(n, id)| n.eq_ignore_ascii_case(name) || id == owner);
        matching.next() == Some((name.as_str(), *owner)) && matching.next().is_none()
    }
}

#[cfg(test)]
#[test]
fn saved_actions_require_one_current_name_and_owner_pair() {
    for action in [SavedPick::Login("first".into(), 1), SavedPick::Forget("first".into(), 1)] {
        assert!(action.owns_row([("second", 2), ("first", 1)]));
        assert!(!action.owns_row([("first", 2)]));
        assert!(!action.owns_row([("other", 1)]));
        assert!(!action.owns_row([("first", 1), ("FIRST", 2)]));
        assert!(!action.owns_row([("first", 1), ("second", 1)]));
    }
}

pub(crate) fn single_pick(mut picks: Vec<SavedPick>, restoring: bool) -> Option<SavedPick> {
    if restoring || picks.len() != 1 { None } else { picks.pop() }
}

#[cfg(test)]
#[test]
fn saved_picker_rejects_simultaneous_actions_and_restored_focus() {
    let first = || SavedPick::Login("first".into(), 1);
    assert!(single_pick(vec![first(), SavedPick::Login("second".into(), 2)], false).is_none());
    assert!(single_pick(vec![first(), SavedPick::Forget("second".into(), 2)], false).is_none());
    assert!(single_pick(vec![first(), SavedPick::Add], false).is_none());
    assert!(single_pick(vec![first()], true).is_none());
    assert!(matches!(single_pick(vec![first()], false), Some(SavedPick::Login(owner, 1)) if owner == "first"));
}

pub(crate) fn isolate_forgotten_account(
    form: &mut LoginForm,
    auto_login: &mut Option<String>,
    wants_offline: &mut bool,
    last_error: &mut Option<String>,
    account: &str,
    owner: u64,
    remaining_saved: usize,
) {
    wipe_secret(&mut form.password);
    wipe_secret(&mut form.code);
    form.bp_forget_confirm = None;
    if form.saved_focus == Some(owner) {
        form.saved_focus = None;
    }
    if form.connection_error.as_ref().is_some_and(|e| e.account.eq_ignore_ascii_case(account)) {
        form.connection_error = None;
    }
    if auto_login.as_deref().is_some_and(|saved| saved.eq_ignore_ascii_case(account)) {
        *auto_login = None;
        *wants_offline = false;
    }
    *last_error = None;
    if remaining_saved == 0 {
        form.offline_once = OfflineOnce::Normal;
        form.saved_first_row = 0;
        form.adding = false;
    }
}

pub(crate) fn forget_saved_account(app: &mut SteamApp, account: &str, owner: u64) {
    if client::store::qa_transfers_active() { return; }
    client::store::remove(account);
    app.saved = client::store::load();
    if owner != 0 {
        client::offline::clear_ephemeral(owner);
        let aliased = app
            .saved
            .iter()
            .any(|a| model::steam_id_to_account(a.steam_id) == model::steam_id_to_account(owner));
        if !aliased {
            let _ = client::offline::purge_account(owner);
            let _ = std::fs::remove_file(client::store::config_dir().join(format!("downloads-{owner}.json")));
        }
    }
    isolate_forgotten_account(
        &mut app.login,
        &mut app.prefs.auto_login,
        &mut app.prefs.wants_offline,
        &mut app.state.last_error,
        account,
        owner,
        app.saved.len(),
    );
}

/// Saved accounts as avatar tiles, like Steam's account switcher.
fn saved(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let offline = app.login.offline_picker();
    let toggle = ui.vertical_centered(|ui| {
        ui.label(w::text_bold(t!("Who's playing?"), 22.0, t.text));
        let hint = if offline { t!("Choose an account for this offline session.") } else { t!("Choose an account to sign in.") };
        ui.label(w::text(hint, 13.5, t.text_dim));
        let label = if offline { t!("Back") } else { t!("Start offline once") };
        ui.link(label).clicked()
    }).inner;
    if toggle {
        app.login.toggle_offline();
        app.state.last_error = None;
        ui.ctx().request_repaint();
        return;
    }
    let restore = app.login.saved_focus.take();
    ui.add_space(8.0);
    let reason = app.login.recovery_notice.map(RecoveryNotice::label)
        .or_else(|| app.login.sign_in_notice.map(crate::offline_ui::SignInNotice::label));
    if let Some(reason) = reason {
        ui.vertical_centered(|ui| ui.label(w::text(format!("{}  {reason}", icons::WARNING), 13.0, t.danger)));
        ui.add_space(8.0);
    }
    let tile = vec2(124.0, 150.0);
    let count = app.saved.len() + usize::from(!offline);
    let gap = 14.0;
    let per_row = (((ui.available_width() + gap) / (tile.x + gap)).floor() as usize).max(1);
    let row_w = per_row.min(count) as f32 * (tile.x + gap) - gap;
    let mut picks = Vec::new();
    let accounts = app.saved.clone();
    egui::ScrollArea::vertical().max_height(ui.available_height() - 10.0).show(ui, |ui| {
        for chunk in (0..count).collect::<Vec<_>>().chunks(per_row) {
            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - row_w) / 2.0).max(0.0));
                ui.spacing_mut().item_spacing.x = gap;
                for &i in chunk {
                    let (_, rect) = ui.allocate_space(tile);
                    let owner = accounts.get(i).map(|a| a.steam_id);
                    let resp = ui.interact(rect, egui::Id::unique(("saved-account", offline, owner)), Sense::click());
                    if restore.is_some() && owner == restore {
                        resp.request_focus();
                        resp.scroll_to_me(None);
                    }
                    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || resp.has_focus(), 0.12);
                    // Every account sits in a grey box; its border lights up on hover.
                    ui.painter().rect_filled(rect, t.corner(), t.raised);
                    ui.painter().rect_stroke(rect, t.corner(), Stroke::new(1.5, w::mix(t.border, t.accent, hover)), egui::StrokeKind::Inside);
                    let pic = Rect::from_center_size(pos2(rect.center().x, rect.top() + 56.0), vec2(92.0, 92.0));
                    if let Some(acc) = accounts.get(i) {
                        if offline {
                            ui.painter().text(pic.center(), Align2::CENTER_CENTER, icons::PLUGS, w::font(32.0), t.accent);
                        } else if !w::paint_cover(ui, pic, &model::art::avatar_full(acc.avatar_hash.as_deref()), CornerRadius::same(8)) {
                            w::skeleton(ui, t, pic, CornerRadius::same(8));
                        }
                        let name = if acc.persona_name.is_empty() { &acc.account_name } else { &acc.persona_name };
                        ui.painter().text(pos2(rect.center().x, pic.bottom() + 18.0), Align2::CENTER_CENTER, name, w::font_semibold(13.5), t.text);
                        ui.painter().text(pos2(rect.center().x, pic.bottom() + 35.0), Align2::CENTER_CENTER, &acc.account_name, w::font(11.5), t.text_faint);
                        if offline {
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                picks.push(SavedPick::Login(acc.account_name.clone(), acc.steam_id));
                            }
                            continue;
                        }
                        // Remove from this PC, shown on hover.
                        let x = Rect::from_center_size(pic.right_top() + vec2(-2.0, 2.0), vec2(22.0, 22.0));
                        let xr = ui.interact(x, egui::Id::unique(("forget", acc.steam_id)), Sense::click());
                        if hover > 0.5 || xr.hovered() || xr.has_focus() {
                            ui.painter().circle_filled(x.center(), 11.0, if xr.hovered() || xr.has_focus() { t.danger } else { t.surface_hover });
                            ui.painter().text(x.center(), Align2::CENTER_CENTER, icons::X, w::font(11.0), t.text);
                        }
                        if xr.on_hover_text(t!("Remove from this PC")).clicked() {
                            picks.push(SavedPick::Forget(acc.account_name.clone(), acc.steam_id));
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            picks.push(SavedPick::Login(acc.account_name.clone(), acc.steam_id));
                        }
                    } else {
                        ui.painter().rect_filled(pic, CornerRadius::same(8), t.surface_hover);
                        ui.painter().text(pic.center(), Align2::CENTER_CENTER, icons::PLUS, w::font(30.0), w::mix(t.text_dim, t.accent, hover));
                        ui.painter().text(pos2(rect.center().x, pic.bottom() + 18.0), Align2::CENTER_CENTER, t!("Add account"), w::font_semibold(13.5), t.text_dim);
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            picks.push(SavedPick::Add);
                        }
                    }
                }
            });
            ui.add_space(gap);
        }
    });
    let pick = single_pick(picks, restore.is_some())
        .filter(|pick| pick.owns_row(app.saved.iter().map(|a| (a.account_name.as_str(), a.steam_id))));
    match pick {
        Some(SavedPick::Login(account, owner)) => {
            queue_saved_pick(app, account, owner);
            ui.ctx().request_repaint();
        }
        Some(SavedPick::Forget(account, owner)) => {
            forget_saved_account(app, &account, owner);
            ui.ctx().request_repaint();
        }
        Some(SavedPick::Add) => {
            app.login.open_add_account();
            app.state.last_error = None;
        }
        None => {}
    }
}

fn label(ui: &mut Ui, t: &Theme, text: &str) {
    ui.label(w::caption_text(t, text));
    ui.add_space(-2.0);
}

fn keyboard_toggle(app: &mut SteamApp, ui: &mut Ui, t: &Theme, open: bool) {
    let kind = if open { w::Kind::Primary } else { w::Kind::Secondary };
    if w::button(ui, t, Some(icons::KEYBOARD), t!("Keyboard"), kind, w::Size::Md)
        .on_hover_text(if open { t!("Hide") } else { t!("Show") })
        .clicked()
    {
        app.login.osk_manual = Some(!open);
    }
}

fn form_and_qr(app: &mut SteamApp, ui: &mut Ui, t: &Theme, phase: &Phase) {
    let busy = !app.login.password_form_editable();
    let osk_open = desktop_osk_visible(app) && !busy;
    if !matches!(app.login.osk_field, Some(LoginField::Account | LoginField::Password)) {
        app.login.osk_field = Some(if app.login.account.is_empty() { LoginField::Account } else { LoginField::Password });
    }
    ui.add_space(if osk_open { 0.0 } else { 6.0 });
    ui.horizontal(|ui| {
        ui.label(w::text_bold(t!("Sign in"), 24.0, t.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| keyboard_toggle(app, ui, t, osk_open));
    });
    ui.add_space(if osk_open { 8.0 } else { 14.0 });
    let qr_w = 210.0;
    let item_spacing = ui.spacing().item_spacing.x;
    let column_gap = 40.0;
    let left_w = ui.available_width() - qr_w - column_gap;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = column_gap;
        // Left: account name and password.
        ui.allocate_ui_with_layout(vec2(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = item_spacing;
            ui.set_width(left_w);
            ui.add_enabled_ui(!busy, |ui| {
                label(ui, t, t!("Sign in with account name"));
                let name = ui.add(egui::TextEdit::singleline(&mut app.login.account).font(w::font(15.0)).desired_width(f32::INFINITY).margin(vec2(12.0, 9.0))).with_edit_menu();
                if name.gained_focus() || name.clicked() {
                    app.login.osk_field = Some(LoginField::Account);
                }
                ui.add_space(if osk_open { 8.0 } else { 12.0 });
                label(ui, t, t!("Password"));
                let mut pass_focus = false;
                let mut pass_lost_enter = false;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let pass_w = (ui.available_width() - 38.0).max(80.0);
                    let pass = ui.add(
                        egui::TextEdit::singleline(&mut app.login.password)
                            .password(!app.login.show_password)
                            .font(w::font(15.0))
                            .desired_width(pass_w)
                            .margin(vec2(12.0, 9.0)),
                    ).with_edit_menu();
                    if pass.gained_focus() || pass.clicked() {
                        app.login.osk_field = Some(LoginField::Password);
                    }
                    pass_focus = pass.has_focus();
                    pass_lost_enter = pass.lost_focus() && ui.input(|i|
                        i.key_pressed(Key::Enter) && !i.key_pressed(Key::Tab)
                            && !i.events.iter().any(|e| matches!(e,
                                egui::Event::PointerButton { .. } | egui::Event::Touch { .. })));
                    let eye_icon = if app.login.show_password { icons::EYE_SLASH } else { icons::EYE };
                    let eye_tip = if app.login.show_password { t!("Hide") } else { t!("Show") };
                    if w::icon_button_sized(ui, t, eye_icon, eye_tip, app.login.show_password, 0, 32.0).clicked() {
                        app.login.show_password = !app.login.show_password;
                    }
                });
                w::autofocus(
                    &name,
                    !osk_open
                        && app.login.account.is_empty()
                        && !pass_focus
                        && app.login.osk_field != Some(LoginField::Password),
                );
                if let Some(e) = app.login.sign_in_notice.map(crate::offline_ui::SignInNotice::key)
                    .or(app.login.password_error.as_deref())
                {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(w::text(format!("{}  {}", icons::WARNING, login_error_text(e)), 12.5, t.danger)).wrap());
                }
                ui.add_space(if osk_open { 6.0 } else { 10.0 });
                let mut remember = app.login.remember_me();
                if ui.checkbox(&mut remember, w::text(t!("Remember me"), 13.0, t.text_dim)).changed() {
                    app.login.set_remember_me(remember);
                    app.client.send(Command::SetRememberLogin(remember));
                }
                ui.add_space(if osk_open { 8.0 } else { 12.0 });
                let ready = !app.login.account.trim().is_empty() && !app.login.password.is_empty();
                let label = if busy { t!("Signing in…") } else { t!("Sign in") };
                let clicked = ui
                    .add_enabled_ui(ready, |ui| {
                        ui.add_sized(vec2(ui.available_width(), if osk_open { 38.0 } else { 44.0 }), egui::Button::new(w::text_bold(label, 15.0, t.on_accent)).fill(t.accent).corner_radius(t.corner_small()))
                    })
                    .inner
                    .clicked();
                if ready && app.login.password_form_editable() && (clicked || pass_lost_enter) {
                    app.client.send(Command::SetRememberLogin(app.login.remember_me()));
                    let cmd = app.login.submit_password();
                    app.client.send(cmd);
                }
            });
            ui.add_space(if osk_open { 8.0 } else { 12.0 });
            ui.horizontal(|ui| {
                if ui.link(w::text(t!("Help, I can't sign in"), 12.5, t.text_dim)).clicked() {
                    crate::links::open_http("https://help.steampowered.com/wizard/HelpWithLogin");
                }
                if !app.saved.is_empty() {
                    ui.label(w::text("·", 12.5, t.text_faint));
                    if ui.link(w::text(t!("Saved accounts"), 12.5, t.text_dim)).clicked() {
                        if let Some(cmd) = app.login.back_to_saved() {
                            app.client.send(cmd);
                        }
                        app.state.last_error = None;
                        ui.ctx().request_repaint();
                    }
                }
            });
        });
        if !shows_form(app) {
            return;
        }
        // Right: QR code.
        ui.allocate_ui_with_layout(vec2(qr_w, 0.0), Layout::top_down(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = item_spacing;
            label(ui, t, t!("Or sign in with QR"));
            ui.add_space(8.0);
            let qr_side = if osk_open { 164.0 } else { 190.0 };
            let (rect, _) = ui.allocate_exact_size(vec2(qr_side, qr_side), Sense::hover());
            if let Some(issue) = app.login.qr.failure() {
                ui.painter().rect_filled(rect, t.corner(), t.raised);
                let (title, detail) = issue.labels();
                let inner = rect.shrink(8.0);
                let mut card = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)));
                card.add_space(if detail.is_some() { 4.0 } else { 26.0 });
                card.label(w::text(if detail.is_some() { icons::PLUGS } else { icons::QR }, 28.0, t.text_faint));
                card.add(egui::Label::new(w::text_semibold(title, 12.5, t.text)).wrap());
                if let Some(text) = detail {
                    card.add(egui::Label::new(w::text(text, 12.0, t.text_dim)).wrap());
                }
            } else if app.login.qr.visible(phase) {
                draw_qr(ui, &app.login.qr, rect);
            } else {
                w::skeleton(ui, t, rect, t.corner());
            }
            ui.add_space(8.0);
            if app.login.qr.failure().is_some() && !app.login.submitted {
                if w::button(ui, t, Some(icons::REFRESH), t!("Get a new code"), w::Kind::Secondary, w::Size::Sm).clicked()
                    && let Some(cmd) = app.login.request_qr(phase, true)
                {
                    app.state.last_error = None;
                    app.client.send(cmd);
                    ui.ctx().request_repaint();
                }
            } else if app.login.qr.visible(phase) {
                ui.add(egui::Label::new(w::text(t!("Use the Steam Mobile App to sign in with a QR code"), 12.0, t.text_dim)).wrap());
            }
        });
    });

    if osk_open && shows_form(app) {
        ui.add_space(10.0);
        let active = app.login.osk_field.unwrap_or(LoginField::Account);
        let go_label = match active {
            LoginField::Account => t!("Continue"),
            _ => t!("Sign in"),
        };
        if let Some(key) = crate::bigpicture::login::draw_desktop(ui, &mut app.login.osk, t, go_label) {
            if let Some(cmd) = apply_form_osk_key(&mut app.login, key, busy) {
                app.client.send(cmd);
            }
        }
    }
}

pub(crate) fn apply_form_osk_key(
    form: &mut LoginForm,
    key: crate::bigpicture::login::OskKey,
    busy: bool,
) -> Option<Command> {
    if busy || !form.password_form_editable() { return None; }
    let field = match form.osk_field {
        Some(LoginField::Password) => LoginField::Password,
        _ => LoginField::Account,
    };
    match field {
        LoginField::Account => {
            if crate::bigpicture::login::apply_key(&mut form.account, key, None, false) {
                form.osk_field = Some(LoginField::Password);
            }
            None
        }
        LoginField::Password => {
            if crate::bigpicture::login::apply_key(&mut form.password, key, None, false)
                && !busy
                && !form.account.trim().is_empty()
                && !form.password.is_empty()
            {
                Some(form.submit_password())
            } else {
                None
            }
        }
        LoginField::GuardCode => None,
    }
}

// Physical Enter and a pointer release can arrive in either order. Only
// dispatch after both buttons have been drawn, with cancellation first.
pub(crate) fn guard_choice(form: &mut LoginForm, submit: bool, cancel: bool) -> Option<Command> {
    if form.cancelling {
        None
    } else if cancel {
        Some(form.cancel_login())
    } else if submit {
        apply_guard_osk_key(form, crate::bigpicture::login::OskKey::Go)
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn guard_cancel_beats_a_simultaneous_submit_and_does_not_repeat() {
    let mut form = LoginForm { code: "ABCDE".into(), ..Default::default() };
    assert!(matches!(guard_choice(&mut form, true, true), Some(Command::CancelLogin)));
    assert!(form.cancelling && form.code.is_empty());
    assert!(guard_choice(&mut form, true, true).is_none());
    let mut form = LoginForm { code: "ABCDE".into(), ..Default::default() };
    assert!(matches!(guard_choice(&mut form, true, false), Some(Command::SubmitCode(_))));
    assert!(guard_choice(&mut form, true, false).is_none());
}

pub(crate) fn apply_guard_osk_key(
    form: &mut LoginForm,
    key: crate::bigpicture::login::OskKey,
) -> Option<Command> {
    if crate::bigpicture::login::apply_key(&mut form.code, key, Some(5), true)
        && form.code.trim().len() == 5
    {
        Some(Command::SubmitCode(std::mem::take(&mut form.code)))
    } else {
        None
    }
}

/// Return the pitch in physical pixels. Reserve a blank margin relative
/// to the symbol size and avoid fractional module seams when it fits.
fn qr_pitch(side_pixels: f32, modules: usize) -> f32 {
    let available = side_pixels / (modules as f32 + 8.0);
    if available >= 1.0 { available.floor() } else { available }
}

pub(crate) fn draw_qr(ui: &Ui, qr: &LoginQr, rect: Rect) {
    let LoginQr::Ready { dark, width: n } = qr else { return };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), Color32::WHITE);
    let ppp = ui.ctx().pixels_per_point();
    let pitch = qr_pitch(rect.width().min(rect.height()) * ppp, *n);
    let side = pitch * *n as f32;
    let left = (rect.center().x * ppp - side * 0.5).round();
    let top = (rect.center().y * ppp - side * 0.5).round();
    for (y, row) in dark.chunks_exact(*n).enumerate() {
        // Emit a single rectangle for each contiguous run of dark modules.
        let mut x = 0;
        while x < row.len() {
            if !row[x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < row.len() && row[x] {
                x += 1;
            }
            let min = pos2((left + start as f32 * pitch) / ppp, (top + y as f32 * pitch) / ppp);
            let max = pos2((left + x as f32 * pitch) / ppp, (top + (y + 1) as f32 * pitch) / ppp);
            p.rect_filled(Rect::from_min_max(min, max), CornerRadius::ZERO, Color32::from_rgb(0x0A, 0x0D, 0x12));
        }
    }
}

fn guard(app: &mut SteamApp, ui: &mut Ui, t: &Theme, guards: &[Guard]) {
    ui.vertical_centered(|ui| {
        ui.label(w::text(icons::SHIELD, 40.0, t.accent));
        ui.add_space(6.0);
        ui.label(w::text_bold(t!("Steam Guard"), 24.0, t.text));
    });
    ui.add_space(12.0);

    let code = guards.iter().find(|g| g.needs_code());
    let confirm = guards.iter().find(|g| matches!(g, Guard::DeviceConfirmation | Guard::EmailConfirmation));

    if let Some(c) = confirm {
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().color(t.accent));
                ui.label(w::text(
                    match c {
                        Guard::DeviceConfirmation => t!("Approve this sign-in in the Steam Mobile App."),
                        _ => t!("Open the confirmation link Steam emailed you."),
                    },
                    14.0,
                    t.text,
                ));
            });
        });
        ui.add_space(10.0);
    }

    let osk_open = desktop_osk_visible(app);
    let mut submit = false;
    if let Some(c) = code {
        app.login.osk_field = Some(LoginField::GuardCode);
        let hint = match c {
            Guard::EmailCode { hint } if !hint.is_empty() => t!("Enter the code Steam emailed to {email}", email = hint),
            Guard::EmailCode { .. } => t!("Enter the code Steam emailed you").to_string(),
            _ => t!("Enter the code from the Steam Mobile App").to_string(),
        };
        ui.label(w::text(if confirm.is_some() { t!("Or type a code instead:").to_string() } else { hint }, 14.0, t.text_dim));
        ui.add_space(8.0);
        let field = ui.add(
            egui::TextEdit::singleline(&mut app.login.code)
                .font(w::font_bold(30.0))
                .char_limit(5)
                .align(Align2::CENTER_CENTER)
                .desired_width(f32::INFINITY)
                .margin(vec2(12.0, if osk_open { 8.0 } else { 12.0 })),
        ).with_edit_menu();
        if field.gained_focus() || field.clicked() {
            app.login.osk_field = Some(LoginField::GuardCode);
        }
        w::autofocus(&field, app.login.code.is_empty());
        app.login.code = app.login.code.to_uppercase();
        if let Some(e) = &app.state.guard_error {
            ui.label(w::text(format!("{}  {}", icons::WARNING, login_error_text(e)), 13.0, t.danger));
        }
        ui.add_space(10.0);
        let ready = app.login.code.trim().len() == 5;
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let mut clicked = false;
        ui.horizontal(|ui| {
            clicked = ui.add_enabled_ui(ready, |ui| w::button(ui, t, None, t!("Continue"), w::Kind::Primary, if osk_open { w::Size::Md } else { w::Size::Lg })).inner.clicked();
            ui.add_space(6.0);
            keyboard_toggle(app, ui, t, osk_open);
        });
        submit = ready && (clicked || enter);
    }

    ui.add_space(8.0);
    let cancel = ui.link(w::text(t!("Cancel"), 13.0, t.text_dim)).clicked();
    if let Some(cmd) = guard_choice(&mut app.login, submit, cancel) {
        app.client.send(cmd);
        return;
    }

    if code.is_some() && osk_open {
        ui.add_space(10.0);
        if let Some(key) = crate::bigpicture::login::draw_desktop(ui, &mut app.login.osk, t, t!("Continue")) {
            if let Some(cmd) = apply_guard_osk_key(&mut app.login, key) {
                app.client.send(cmd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::login::OskKey;

    #[test]
    fn desktop_back_ignores_repeat_blur_composition_and_shortcuts() {
        let escape = egui::Event::Key {
            key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        assert!(desktop_back_pressed(std::slice::from_ref(&escape)));
        assert!(!desktop_back_pressed(&[escape.clone(), egui::Event::WindowFocused(false)]));
        assert!(!desktop_back_pressed(&[egui::Event::Ime(egui::ImeEvent::Commit("编辑".into())), escape.clone()]));
        let mut repeated = escape.clone();
        if let egui::Event::Key { repeat, .. } = &mut repeated { *repeat = true; }
        assert!(!desktop_back_pressed(&[repeated]));
        let mut modified = escape;
        if let egui::Event::Key { modifiers, .. } = &mut modified { *modifiers = egui::Modifiers::SHIFT; }
        assert!(!desktop_back_pressed(&[modified]));
    }

    #[test]
    fn login_errors_keep_runtime_values_and_unknown_diagnostics() {
        let detail = "test: {detail}";
        assert_eq!(login_error_text("http: test: {detail}"), t!("http: {detail}", detail = detail));
        assert_eq!(login_error_text("No saved login for sample"), t!("No saved login for {account}", account = "sample"));
        for msg in ["The saved sign-in for sample", "unknown: test", "request timed out"] {
            assert_eq!(login_error_text(msg), i18n::tr_dyn(msg));
        }
    }

    #[test]
    fn qr_pitch_leaves_clear_edges_at_fractional_display_scales() {
        for side in [164.0, 190.0, 224.0] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for width in [21, 33, 41, 57] {
                    let pixels = side * scale;
                    let pitch = qr_pitch(pixels, width);
                    assert!(pitch >= 1.0 && pitch.fract() == 0.0);
                    assert!(pitch * (width as f32 + 8.0) <= pixels);
                }
            }
        }
    }

    #[test]
    fn qr_retry_is_explicit_after_failure_and_does_not_cross_saved_login() {
        let mut form = LoginForm::default();
        let idle = Phase::LoggedOut;
        assert!(matches!(form.request_qr(&idle, false), Some(Command::LoginQr)));
        assert!(form.request_qr(&idle, false).is_none());
        form.on_failed("request timed out", false);
        assert_eq!(form.qr.failure(), Some(QrFailure::FirstConnection));
        assert!(form.request_qr(&idle, false).is_none());
        assert!(matches!(form.request_qr(&idle, true), Some(Command::LoginQr)));
        assert!(form.request_qr(&idle, true).is_none());
        form.on_failed("websocket: fixture", true);
        assert_eq!(form.qr.failure(), Some(QrFailure::Connection));
        assert!(form.back_to_saved().is_none());
        form.toggle_offline();
        assert!(form.request_qr(&idle, false).is_none());
        let _ = form.begin_saved("fixture".into(), 11, None, false);
        assert!(form.request_qr(&idle, true).is_none());
        assert!(!form.admit_event(&client::Event::QrChallenge { url: String::new() }));
    }

    #[test]
    fn qr_unreadable_replaces_old_pixels_and_back_cancels_polling() {
        let mut form = LoginForm { qr: LoginQr::Ready { dark: vec![true], width: 1 }, ..Default::default() };
        let active = Phase::Qr(String::new());
        assert!(form.qr.visible(&active));
        assert!(!form.qr.visible(&Phase::Connecting));
        form.receive_qr("");
        assert_eq!(form.qr.failure(), Some(QrFailure::Unreadable));
        assert!(!form.qr.visible(&active));
        assert!(form.request_qr(&active, false).is_none());
        assert!(matches!(form.request_qr(&active, true), Some(Command::LoginQr)));
        assert!(form.request_qr(&active, true).is_none());
        form.receive_qr(" ");
        assert!(matches!(form.back_to_saved(), Some(Command::CancelLogin)));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: String::new() }));
        assert!(form.back_to_saved().is_none());
    }

    #[test]
    fn qr_after_guard_cancel_does_not_report_expiry() {
        let mut form = LoginForm { submitted: true, adding: true, ..Default::default() };
        let _ = form.cancel_login();
        assert_eq!(form.qr.failure(), Some(QrFailure::Cancelled));
        assert!(form.request_qr(&Phase::LoggedOut, true).is_none());
        assert!(form.admit_event(&client::Event::LoginCancelled));
        assert!(form.request_qr(&Phase::LoggedOut, false).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));
    }

    #[test]
    fn stale_failure_cannot_reopen_a_cancelled_or_replaced_saved_account() {
        let mut form = LoginForm { signing_in: Some("Alice".into()), ..Default::default() };
        assert!(form.awaiting_saved("alice"));
        let _ = form.cancel_login();
        assert!(!form.awaiting_saved("Alice"));
        assert!(form.qr.failure().is_none()); // opening Add Account later should offer a fresh QR
        form.signing_in = Some("Bob".into());
        assert!(!form.awaiting_saved("Alice"));
        assert!(form.awaiting_saved("Bob"));
    }

    #[test]
    fn returning_to_saved_accounts_cancels_once_and_forgets_the_form() {
        let mut form = LoginForm {
            account: "fixture".into(), password: "dummy".into(), code: "ABCDE".into(),
            qr: LoginQr::Ready { dark: vec![true], width: 1 }, adding: true,
            ..Default::default()
        };
        assert!(matches!(form.back_to_saved(), Some(Command::CancelLogin)));
        assert!(form.back_to_saved().is_none());
        assert!(form.account.is_empty() && form.password.is_empty() && form.code.is_empty());
        assert!(matches!(form.qr, LoginQr::Idle) && !form.adding);
        assert!(form.admit_event(&client::Event::LoginCancelled));
        form.submitted = true;
        form.adding = true;
        form.code = "ABC".into();
        assert!(matches!(form.cancel_login(), Command::CancelLogin));
        assert!(form.adding && form.qr.failure().is_some() && !form.submitted && form.code.is_empty());
    }

    #[test]
    fn saved_offline_splash_uses_request_not_another_accounts_preference() {
        let mut form = LoginForm::default();
        let _ = form.begin_saved("one".into(), 11, Some("ONE"), true);
        assert!(form.loading_offline);
        assert!(!form.admit_event(&client::Event::ConnectionError {
            account: "one".into(), message: String::new(), offline_ready: true,
        }));
        form.on_failed("No offline data for this account", true);
        assert!(!form.loading_offline);
        let _ = form.begin_saved("two".into(), 22, Some("one"), true);
        assert!(!form.loading_offline);
        assert!(form.admit_event(&client::Event::ConnectionError {
            account: "two".into(), message: String::new(), offline_ready: true,
        }));
    }

    #[test]
    fn saved_login_checks_identity_before_state_apply_in_both_modes() {
        use client::Event;
        for offline in [false, true] {
            let mut form = LoginForm::default();
            form.begin_saved("second".into(), 22, Some("second"), offline).unwrap();
            assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "second".into() }));
            assert!(!form.admit_event(&Event::LoggedIn { steam_id: 22, account: "first".into() }));
            assert!(form.admit_event(&Event::LoggedIn { steam_id: 22, account: "SECOND".into() }));
        }
        let mut qr = LoginForm { qr: LoginQr::Waiting, ..Default::default() };
        assert!(qr.admit_event(&Event::LoggedIn { steam_id: 11, account: "first".into() }));
    }

    #[test]
    fn saved_login_failure_restores_owner_without_poisoning_add_account() {
        let mut form = LoginForm { osk_manual: Some(false), ..Default::default() };
        let _ = form.begin_saved("second".into(), 22, Some("first"), true);
        form.on_failed("fixture", true);
        assert_eq!(form.saved_focus, Some(22));
        assert!(form.signing_in.is_none());
        form.open_add_account();
        assert!(form.adding && form.qr.failure().is_none() && !form.submitted && form.password_error.is_none());
        assert_eq!(form.osk_manual, Some(false));
        assert_eq!(form.saved_focus, None);
    }

    #[test]
    fn offline_once_rejects_late_login_cancel_and_online_error_before_state_apply() {
        use client::{Event, Link};
        let mut form = LoginForm::default();
        form.toggle_offline();
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "first".into() }));
        assert!(!form.admit_event(&Event::Link(Link::Online)));
        let _ = form.begin_saved("second".into(), 22, Some("first"), false);
        assert!(!form.admit_event(&Event::LoginCancelled));
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 22, account: "second".into() }));
        assert!(!form.admit_event(&Event::Link(Link::Online)));
        assert!(form.admit_event(&Event::Link(Link::Offline)));
        for (id, name) in [(11, "first"), (22, "first"), (11, "second")] {
            assert!(!form.admit_event(&Event::LoggedIn { steam_id: id, account: name.into() }));
            assert!(!form.admit_event(&Event::ConnectionError {
                account: name.into(), message: "fixture".into(), offline_ready: true,
            }));
        }
        assert!(!form.admit_event(&Event::Apps(Vec::new())));
        assert!(form.admit_event(&Event::LoggedIn { steam_id: 22, account: "SECOND".into() }));
    }

    #[test]
    fn offline_once_qr_back_fences_cancel_before_another_saved_selection() {
        use client::Event;
        let mut form = LoginForm { qr: LoginQr::Waiting, adding: true, ..Default::default() };
        assert!(matches!(form.back_to_saved(), Some(Command::CancelLogin)));
        assert!(form.back_to_saved().is_none());
        assert!(form.cancelling);
        assert!(!form.admit_event(&Event::QrChallenge { url: "fixture".into() }));
        assert!(!form.admit_event(&Event::LoginFailed("old".into())));
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "first".into() }));
        assert!(form.begin_saved("second".into(), 22, None, false).is_none());
        assert!(form.admit_event(&Event::LoggedOut { reason: "Logged out".into() }));
        assert!(!form.cancelling);
        form.toggle_offline();
        assert!(matches!(form.begin_saved("second".into(), 22, None, false),
            Some(Command::StartOffline { account }) if account == "second"));
        assert!(!form.admit_event(&Event::LoginCancelled));
    }

    #[test]
    fn offline_once_cancel_then_reselect_does_not_reuse_previous_link() {
        use client::{Event, Link};
        let mut form = LoginForm::default();
        form.toggle_offline();
        let _ = form.begin_saved("first".into(), 11, None, false);
        assert!(form.admit_event(&Event::Link(Link::Offline)));
        let _ = form.cancel_login();
        assert!(!form.admit_event(&Event::LoginFailed("old".into())));
        assert!(form.admit_event(&Event::LoginCancelled));
        form.offline_once = form.offline_once.after(&Event::LoginCancelled);
        assert!(form.offline_picker());
        let _ = form.begin_saved("second".into(), 22, None, false);
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 22, account: "second".into() }));
        let reason = "No offline data for this account";
        assert!(form.admit_event(&Event::LoginFailed(reason.into())));
        form.on_failed(reason, true);
        assert!(form.offline_picker());
        assert_eq!(form.saved_focus, Some(22));
        assert!(!form.qr.active() && !form.cancelling);
    }

    #[test]
    fn offline_once_uses_selected_account_only_and_keeps_failure_local() {
        let mut form = LoginForm { bp_forget_confirm: Some(("first".into(), 1, 1.0)), ..Default::default() };
        form.toggle_offline();
        assert!(form.bp_forget_confirm.is_none());
        assert!(matches!(form.begin_saved("second".into(), 22, Some("first"), false),
            Some(Command::StartOffline { account }) if account == "second"));
        assert!(form.begin_saved("first".into(), 11, Some("first"), true).is_none());
        form.on_failed("No offline data for this account", true);
        assert!(form.offline_picker());
        assert_eq!(form.saved_focus, Some(22));
        assert!(form.qr.failure().is_none() && form.password_error.is_none());
        form.toggle_offline();
        assert!(matches!(form.begin_saved("second".into(), 22, Some("first"), true),
            Some(Command::LoginSaved { account }) if account == "second"));
    }

    #[test]
    fn offline_once_protects_preferences_until_logout_even_with_empty_apps() {
        use client::Event;
        let mut mode = OfflineOnce::Starting;
        for event in [
            Event::Link(client::Link::Offline),
            Event::LoggedIn { steam_id: 22, account: "second".into() },
            Event::Apps(Vec::new()),
            Event::LoggedOut { reason: "Logged out".into() },
        ] {
            assert!(mode.protected());
            mode = mode.after(&event);
        }
        assert_eq!(mode, OfflineOnce::Normal);
    }

    #[test]
    fn offline_once_cancel_does_not_rearm_on_late_success() {
        let mut form = LoginForm::default();
        form.toggle_offline();
        let _ = form.begin_saved("second".into(), 22, None, false);
        assert!(matches!(form.cancel_login(), Command::CancelLogin));
        let late = client::Event::LoggedIn { steam_id: 22, account: "second".into() };
        assert_eq!(form.offline_once.after(&late), OfflineOnce::Cancelling);
        assert_eq!(form.offline_once.after(&client::Event::LoginCancelled), OfflineOnce::Picker);
        assert_eq!(form.offline_once.after(&client::Event::LoggedOut { reason: String::new() }), OfflineOnce::Picker);
    }

    #[test]
    fn saved_picker_keeps_offline_only_for_the_previous_account() {
        assert!(matches!(saved_login("Alice".into(), Some("alice"), true),
            Command::StartOffline { account } if account == "Alice"));
        for (previous, offline) in [(None, true), (Some("Bob"), true), (Some("Alice"), false)] {
            assert!(matches!(saved_login("Alice".into(), previous, offline),
                Command::LoginSaved { account } if account == "Alice"));
        }
    }

    #[test]
    fn tall_window_only_when_form_or_guard_and_osk_visible() {
        assert!(wants_tall_window_parts(false, false, false, true, false, true));
        assert!(wants_tall_window_parts(false, false, false, false, true, true));
        assert!(!wants_tall_window_parts(false, false, false, true, false, false));
        assert!(!wants_tall_window_parts(true, false, false, true, false, true));
        assert!(!wants_tall_window_parts(false, true, false, true, false, true));
        assert!(!wants_tall_window_parts(false, false, true, true, false, true));
        assert!(!wants_tall_window_parts(false, false, false, false, false, true));
    }

    #[test]
    fn w47_password_input_is_single_flight_before_connecting_and_new_form_visit() {
        use crate::bigpicture::login::OskKey;
        let mut form = LoginForm::default();
        let old = form.ui_input_visit();
        form.account = "fixture-account".into();
        form.password = "fixture-password".into();
        form.osk_field = Some(LoginField::Password);
        assert!(form.request_qr(&Phase::LoggedOut, false).is_some());
        assert_eq!(form.ui_input_visit(), old, "background QR does not steal the field");
        assert!(form.password_form_editable());
        assert!(matches!(apply_form_osk_key(&mut form, OskKey::Go, false),
            Some(Command::LoginPassword { .. })));
        let pending = form.ui_input_visit();
        assert_ne!(pending, old);
        assert!(!form.password_form_editable(), "no Connecting event yet");
        assert!(apply_form_osk_key(&mut form, OskKey::Char('x'), false).is_none());
        assert!(form.password.is_empty());
        assert!(apply_form_osk_key(&mut form, OskKey::Go, false).is_none());
        assert!(form.request_qr(&Phase::LoggedOut, true).is_none());
        form.on_failed("fixture error", true);
        assert_ne!(form.ui_input_visit(), pending);
        assert!(form.password_form_editable());
        assert!(form.password.is_empty() && !form.bp_osk_open);
        assert!(form.password_error.is_some());
        let failed = form.ui_input_visit();
        form.open_add_account();
        assert_ne!(form.ui_input_visit(), failed);
        assert!(form.password_error.is_none());
        assert_eq!(form.osk_field, Some(LoginField::Account));
    }

    #[test]
    fn desktop_osk_progresses_account_to_password_and_submits() {
        let mut form = LoginForm {
            osk_field: Some(LoginField::Account),
            show_password: true,
            ..Default::default()
        };
        assert!(apply_form_osk_key(&mut form, OskKey::Char('a'), false).is_none());
        assert!(apply_form_osk_key(&mut form, OskKey::Char('b'), false).is_none());
        assert_eq!(form.account, "ab");
        // Go on Account advances to Password without submitting.
        assert!(apply_form_osk_key(&mut form, OskKey::Go, false).is_none());
        assert_eq!(form.osk_field, Some(LoginField::Password));

        // Typing symbols into Password preserves case & symbols.
        for ch in ['P', '!', '@', '9'] {
            assert!(apply_form_osk_key(&mut form, OskKey::Char(ch), false).is_none());
        }
        assert_eq!(form.password, "P!@9");
        let cmd = apply_form_osk_key(&mut form, OskKey::Go, false);
        match cmd {
            Some(Command::LoginPassword { account, password }) => {
                assert_eq!(account, "ab");
                assert_eq!(password, "P!@9");
            }
            other => panic!("expected LoginPassword, got {other:?}"),
        }
        assert!(form.password.is_empty());
        assert!(!form.show_password);
        assert!(form.submitted);
    }

    #[test]
    fn desktop_osk_guard_code_uppercases_caps_at_five_and_submits() {
        let mut form = LoginForm {
            osk_field: Some(LoginField::GuardCode),
            ..Default::default()
        };
        for ch in ['x', 'y', '1', '2'] {
            assert!(apply_guard_osk_key(&mut form, OskKey::Char(ch)).is_none());
        }
        // Only 4 chars so far: Go does not submit yet.
        assert!(apply_guard_osk_key(&mut form, OskKey::Go).is_none());
        assert!(apply_guard_osk_key(&mut form, OskKey::Char('z')).is_none());
        assert!(apply_guard_osk_key(&mut form, OskKey::Char('q')).is_none());
        assert_eq!(form.code, "XY12Z");
        match apply_guard_osk_key(&mut form, OskKey::Go) {
            Some(Command::SubmitCode(code)) => assert_eq!(code, "XY12Z"),
            other => panic!("expected SubmitCode, got {other:?}"),
        }
        assert!(form.code.is_empty());
    }

    #[test]
    fn password_error_survives_background_qr_refresh_and_clears_on_resubmit() {
        let mut form = LoginForm {
            account: "alice".into(),
            password: "wrong".into(),
            qr: LoginQr::Waiting,
            ..Default::default()
        };
        let _ = form.submit_password();
        assert!(form.submitted);
        assert!(form.password_error.is_none());

        // Password login fails: error is kept on LoginForm even though QR resets.
        form.on_failed("Incorrect account name or password", true);
        assert_eq!(form.password_error.as_deref(), Some("Incorrect account name or password"));
        assert!(!form.submitted);
        assert!(!form.qr.active());
        assert!(form.qr.failure().is_none());

        // A later QR expiry (submitted == false) must not wipe the password error.
        form.on_failed("The login session expired, try again", true);
        assert!(form.qr.failure().is_some());
        assert_eq!(form.password_error.as_deref(), Some("Incorrect account name or password"));

        // Submitting a new password clears the stale error.
        form.password = "better".into();
        let _ = form.submit_password();
        assert!(form.password_error.is_none());
    }

    #[test]
    fn w32_login_recovery_splash_offline_switch_is_immediate_single_use_and_drops_stale_connection_error() {
        use client::{Event, Link};
        let mut form = LoginForm {
            signing_in: Some("Alice".into()),
            saved_focus: Some(42),
            splash_offline_ready: true,
            ..Default::default()
        };
        assert!(form.can_start_offline_now());
        assert!(!form.start_offline_now(|cmd| {
            assert!(matches!(cmd, Command::StartOffline { account } if account == "Alice"));
            false
        }));
        assert!(form.can_start_offline_now());
        assert_eq!(form.offline_once, OfflineOnce::Normal);
        assert_eq!(form.recovery_notice, Some(RecoveryNotice::QueueRejected));
        assert!(form.start_offline_now(|cmd| {
            assert!(matches!(cmd, Command::StartOffline { account } if account == "Alice"));
            true
        }));
        assert!(form.loading_offline);
        assert!(!form.splash_offline_ready);
        assert_eq!(form.offline_once, OfflineOnce::Starting);
        assert!(!form.can_start_offline_now());
        assert!(!form.start_offline_now(|_| panic!("no admission expected")));
        // Stale online errors or late online LoggedIn before Link::Offline are rejected.
        assert!(!form.admit_event(&Event::ConnectionError {
            account: "Alice".into(),
            message: "websocket: IO error: failed to lookup address information: No address associated with hostname".into(),
            offline_ready: true,
        }));
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 42, account: "Alice".into() }));
        assert!(!form.admit_event(&Event::Link(Link::Offline)));
        assert!(form.admit_event(&Event::Connecting));
        assert!(form.admit_event(&Event::Link(Link::Offline)));
        assert!(form.admit_event(&Event::LoggedIn { steam_id: 42, account: "alice".into() }));
    }

    #[test]
    fn w32_login_recovery_splash_cancel_clears_offline_ready_and_returns_cancel_command() {
        let mut form = LoginForm {
            signing_in: Some("Alice".into()),
            saved_focus: Some(42),
            splash_offline_ready: true,
            ..Default::default()
        };
        assert!(matches!(form.cancel_login(), Command::CancelLogin));
        assert!(form.cancelling);
        assert!(form.signing_in.is_none());
        assert!(!form.splash_offline_ready);
        assert!(!form.can_start_offline_now());
        assert!(!form.start_offline_now(|_| panic!("no admission expected")));
    }

    #[test]
    fn login_errors_never_echo_passwords_guard_codes_or_tokens() {
        let jwt = "eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiI3NjU2MTE5ODAwMDAwMDAwMSJ9.signature_bytes_99";
        let err = login_error_text(&format!("http: refresh_token={jwt}&other=ok"));
        assert!(!err.contains(jwt), "JWT leaked: {err}");
        assert!(!err.contains("signature_bytes_99"), "JWT sig leaked: {err}");
        assert!(err.contains("[REDACTED]"));

        let bearer = login_error_text("websocket: Authorization: Bearer secretTok12345 failed");
        assert!(!bearer.contains("secretTok12345"));
        assert!(bearer.contains("[REDACTED]"));

        let pw_err = login_error_text("could not encrypt password: password=MySecretPass!9");
        assert!(!pw_err.contains("MySecretPass!9"));
        assert!(pw_err.contains("[REDACTED]"));

        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            code: "ZXCVB".into(),
            submitted: true,
            ..Default::default()
        };
        form.on_failed("rejected MySecretPass!9 and ZXCVB", true);
        let stored = form.password_error.as_deref().unwrap_or_default();
        assert!(!stored.contains("MySecretPass!9"));
        assert!(!stored.contains("ZXCVB"));
        assert!(stored.contains("[REDACTED]"));
        assert!(form.password.is_empty());
        assert!(form.code.is_empty());
    }

    #[test]
    fn stale_qr_challenge_cannot_hijack_submitted_password_login_and_expired_qr_refreshes_cleanly() {
        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            ..Default::default()
        };
        assert!(matches!(form.request_qr(&Phase::LoggedOut, false), Some(Command::LoginQr)));
        assert!(form.admit_event(&client::Event::QrChallenge { url: "https://s.team/q/1/abc".into() }));
        form.receive_qr("https://s.team/q/1/abc");
        assert!(form.qr.visible(&Phase::Qr("https://s.team/q/1/abc".into())));

        // Submitting password takes ownership; late QR challenges from the old poll are dropped.
        let _ = form.submit_password();
        assert!(!form.admit_event(&client::Event::QrChallenge { url: "https://s.team/q/1/stale".into() }));

        // Password fails -> QR resets to Idle and can request a fresh code, then expire and refresh cleanly.
        form.on_failed("Incorrect account name or password", true);
        assert!(matches!(form.request_qr(&Phase::LoggedOut, false), Some(Command::LoginQr)));
        form.on_failed("The login session expired, try again", true);
        assert_eq!(form.qr.failure(), Some(QrFailure::Expired));
        assert!(form.request_qr(&Phase::LoggedOut, false).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));
        assert!(form.admit_event(&client::Event::QrChallenge { url: "https://s.team/q/1/fresh".into() }));
    }

    #[test]
    fn refusing_remember_me_requests_ephemeral_purge_and_survives_cancel_and_reconnect() {
        use client::Event;
        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            ..Default::default()
        };
        assert!(form.remember_me());
        form.set_remember_me(false);
        assert!(!form.remember_me());

        // Cancelling Guard keeps the user's "Remember me = false" choice and wipes secrets.
        let _ = form.submit_password();
        let _ = form.cancel_login();
        assert!(!form.remember_me());
        assert!(form.password.is_empty() && form.code.is_empty());
        assert!(form.admit_event(&Event::LoginCancelled));

        // Completing login with Remember me = false requests immediate credential & cache purge.
        form.password = "MySecretPass!9".into();
        let _ = form.submit_password();
        let logged_in = Event::LoggedIn { steam_id: 76561198000000001, account: "alice".into() };
        assert_eq!(form.remember_action_for(&logged_in), RememberAction::PurgeAndMarkEphemeral);
        assert!(form.admit_event(&logged_in));

        // After LoginForm resets to Default on LoggedIn, a later reconnect does NOT re-enable persistence.
        let idle = LoginForm::default();
        assert_eq!(idle.remember_action_for(&logged_in), RememberAction::None);

        // A new explicit login with Remember me = true restores persistent mode.
        let mut next = LoginForm { account: "alice".into(), password: "MySecretPass!9".into(), ..Default::default() };
        let _ = next.submit_password();
        assert_eq!(next.remember_action_for(&logged_in), RememberAction::MarkPersistent);
    }

    #[test]
    fn forgetting_account_isolates_prefs_focus_errors_and_secrets() {
        let mut form = LoginForm {
            password: "MySecretPass!9".into(),
            code: "ABCDE".into(),
            saved_focus: Some(11),
            saved_first_row: 2,
            adding: true,
            offline_once: OfflineOnce::Picker,
            bp_forget_confirm: Some(("alice".into(), 11, 9.0)),
            connection_error: Some(crate::offline_ui::ConnectionError {
                account: "Alice".into(),
                message: "offline".into(),
                offline_ready: true,
            }),
            ..Default::default()
        };
        let mut auto_login = Some("ALICE".into());
        let mut wants_offline = true;
        let mut last_error = Some("No offline data for this account".into());

        // Removing another account leaves Bob's auto_login intact, but removing Alice clears Alice's state.
        let mut bob_auto = Some("bob".into());
        let mut bob_offline = true;
        isolate_forgotten_account(&mut form, &mut bob_auto, &mut bob_offline, &mut last_error, "alice", 11, 1);
        assert_eq!(bob_auto.as_deref(), Some("bob"));
        assert!(bob_offline);
        assert!(form.password.is_empty() && form.code.is_empty());
        assert!(form.bp_forget_confirm.is_none());
        assert!(form.saved_focus.is_none());
        assert!(form.connection_error.is_none());
        assert!(last_error.is_none());

        // Removing the matching auto_login account (and last saved account) clears auto_login, wants_offline, and picker state.
        isolate_forgotten_account(&mut form, &mut auto_login, &mut wants_offline, &mut last_error, "alice", 11, 0);
        assert!(auto_login.is_none());
        assert!(!wants_offline);
        assert_eq!(form.offline_once, OfflineOnce::Normal);
        assert_eq!(form.saved_first_row, 0);
        assert!(!form.adding);
    }

    #[test]
    fn c01_06_expired_qr_refresh_rejects_stale_challenge_and_accepts_new_one() {
        let mut form = LoginForm::default();
        let old_url = "https://s.team/q/1/expired-challenge";
        let new_url = "https://s.team/q/1/fresh-challenge";

        assert!(matches!(form.request_qr(&Phase::LoggedOut, false), Some(Command::LoginQr)));
        assert!(form.admit_event(&client::Event::QrChallenge { url: old_url.into() }));
        form.receive_qr(old_url);
        assert!(form.qr.visible(&Phase::Qr(old_url.into())));

        // QR expires: automatic retry stays off, explicit refresh requests a new code.
        form.on_failed("The login session expired, try again", false);
        assert_eq!(form.qr.failure(), Some(QrFailure::Expired));
        assert!(form.request_qr(&Phase::LoggedOut, false).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));

        // A late/stale challenge carrying the expired URL is rejected.
        assert!(!form.admit_event(&client::Event::QrChallenge { url: old_url.into() }));
        assert!(!form.qr.visible(&Phase::Qr(old_url.into())));

        // A genuinely fresh challenge is admitted and rendered.
        assert!(form.admit_event(&client::Event::QrChallenge { url: new_url.into() }));
        form.receive_qr(new_url);
        assert!(form.qr.visible(&Phase::Qr(new_url.into())));
    }

    #[test]
    fn refreshed_qr_cancel_drops_old_challenge_and_preserves_ephemeral_choice() {
        let mut form = LoginForm::default();
        form.set_remember_me(false);
        let url = "https://s.team/q/1/fixture-expired";
        let fresh = "https://s.team/q/1/fixture-fresh";
        assert!(form.request_qr(&Phase::LoggedOut, true).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, false), Some(Command::LoginQr)));
        assert!(form.admit_event(&client::Event::QrChallenge { url: url.into() }));
        form.receive_qr(url);
        form.on_failed("The login session expired, try again", false);
        assert_eq!(form.qr.failure(), Some(QrFailure::Expired));
        assert!(form.request_qr(&Phase::LoggedOut, false).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: url.into() }));
        assert!(matches!(form.cancel_login(), Command::CancelLogin));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: url.into() }));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: fresh.into() }));
        assert!(form.request_qr(&Phase::LoggedOut, true).is_none());
        assert!(form.admit_event(&client::Event::LoginCancelled));
        assert!(!form.remember_me());
        assert!(!form.qr.visible(&Phase::Qr(url.into())));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: fresh.into() }));
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));
        assert!(!form.admit_event(&client::Event::QrChallenge { url: url.into() }));
        assert!(form.admit_event(&client::Event::QrChallenge { url: fresh.into() }));
    }

    #[test]
    fn c01_07_cancel_login_and_steam_guard_return_cleanly_to_safe_state() {
        use client::Event;
        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            code: "ZXCVB".into(),
            adding: true,
            show_password: true,
            ..Default::default()
        };
        let _ = form.submit_password();
        form.code = "QWERT".into();

        // Cancelling during Steam Guard wipes secrets, enters cancelling fence, and blocks late events.
        assert!(matches!(form.cancel_login(), Command::CancelLogin));
        assert!(form.cancelling);
        assert!(!form.submitted);
        assert!(!form.show_password);
        assert!(form.password.is_empty());
        assert!(form.code.is_empty());
        assert_eq!(form.account, "alice");
        assert_eq!(form.qr.failure(), Some(QrFailure::Cancelled));
        assert!(!form.admit_event(&Event::LoggedIn { steam_id: 42, account: "alice".into() }));
        assert!(!form.admit_event(&Event::LoginFailed("late".into())));

        // Engine acknowledges cancel -> safe state restored, user can retry password or request a new QR.
        assert!(form.admit_event(&Event::LoginCancelled));
        assert!(!form.cancelling);
        assert!(form.request_qr(&Phase::LoggedOut, false).is_none());
        assert!(matches!(form.request_qr(&Phase::LoggedOut, true), Some(Command::LoginQr)));
    }

    #[test]
    fn c01_08_auth_failure_scrubs_json_cookie_and_credential_secrets_and_allows_retry() {
        let json_err = login_error_text(
            r#"http: {"refresh_token": "tok_live_987654", "password": "MySecretPass!9", "guard_data": "gd_secret_42"}"#,
        );
        assert!(!json_err.contains("tok_live_987654"), "refresh_token leaked: {json_err}");
        assert!(!json_err.contains("MySecretPass!9"), "password leaked: {json_err}");
        assert!(!json_err.contains("gd_secret_42"), "guard_data leaked: {json_err}");
        assert!(json_err.contains("[REDACTED]"));

        let cookie_err = login_error_text("http: Set-Cookie steamLoginSecure=76561198000000001%7C%7Csecret_tok; sessionid=abc12345");
        assert!(!cookie_err.contains("secret_tok"), "cookie leaked: {cookie_err}");
        assert!(!cookie_err.contains("abc12345"), "sessionid leaked: {cookie_err}");
        assert!(cookie_err.contains("[REDACTED]"));

        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            code: "ABCDE".into(),
            show_password: true,
            ..Default::default()
        };
        let _ = form.submit_password();
        form.on_failed("http: password=MySecretPass!9 twofactorcode=ABCDE rejected", true);
        let stored = form.password_error.as_deref().unwrap_or_default();
        assert!(!stored.contains("MySecretPass!9"));
        assert!(!stored.contains("ABCDE"));
        assert!(stored.contains("[REDACTED]"));
        assert!(!form.submitted);
        assert!(!form.show_password);
        assert!(form.password.is_empty());
        assert!(form.code.is_empty());
        assert_eq!(form.account, "alice");

        // User can immediately retry without stale error lingering.
        form.password = "NewPassword!2".into();
        let retry = form.submit_password();
        assert!(matches!(retry, Command::LoginPassword { ref account, ref password } if account == "alice" && password == "NewPassword!2"));
        assert!(form.password_error.is_none());
        assert!(form.password.is_empty());
    }

    #[test]
    fn clean_logout_resets_login_form_secrets_and_remember_state() {
        let mut form = LoginForm {
            account: "alice".into(),
            password: "MySecretPass!9".into(),
            code: "12345".into(),
            submitted: true,
            forget_after_login: true,
            bp_forget_confirm: Some(("alice".into(), 11, 5.0)),
            show_password: true,
            password_error: Some("fixture".into()),
            osk_manual: Some(false),
            saved_focus: Some(11),
            retired_qr_hash: Some(qr_url_hash("https://s.team/q/1/old")),
            ..Default::default()
        };
        let logged_out = client::Event::LoggedOut { reason: "Logged out".into() };
        assert!(form.admit_event(&logged_out));
        assert!(form.password.is_empty());
        assert!(form.code.is_empty());
        assert!(!form.submitted);
        assert!(form.remember_me());
        assert!(form.bp_forget_confirm.is_none());
        assert!(form.account.is_empty());
        assert!(!form.show_password);
        assert!(form.password_error.is_none());
        assert!(form.saved_focus.is_none());
        assert_eq!(form.osk_manual, Some(false));
        assert_eq!(form.remember_action_for(&client::Event::LoggedIn {
            steam_id: 22, account: "next".into()
        }), RememberAction::None);
        assert!(matches!(form.request_qr(&Phase::LoggedOut, false), Some(Command::LoginQr)));
        assert!(!form.admit_event(&client::Event::QrChallenge {
            url: "https://s.team/q/1/old".into()
        }));

        // The same receipt can acknowledge a cancellation, not a clean
        // logout. Do not erase the user's unchecked remember choice or picker.
        let mut cancelling = LoginForm { forget_after_login: true, ..Default::default() };
        cancelling.toggle_offline();
        let _ = cancelling.begin_saved("fixture".into(), 22, None, false);
        cancelling.set_remember_me(false);
        assert!(matches!(cancelling.cancel_login(), Command::CancelLogin));
        assert!(cancelling.admit_event(&logged_out));
        assert!(!cancelling.cancelling);
        assert!(!cancelling.remember_me());
        assert_eq!(cancelling.offline_once, OfflineOnce::Cancelling);
        assert_eq!(cancelling.offline_once.after(&logged_out), OfflineOnce::Picker);

        // The event pump must still see the protected active one-time mode
        // before it transitions on logout, so persistent prefs stay intact.
        let mut active = LoginForm { offline_once: OfflineOnce::Active, ..Default::default() };
        assert!(active.admit_event(&logged_out));
        assert!(active.offline_once.protected());
        assert_eq!(active.offline_once.after(&logged_out), OfflineOnce::Normal);
    }
}

#[cfg(test)]
#[test]
fn w32_login_recovery_boot_offline_is_one_shot_and_never_steals_a_manual_or_different_account() {
    let initial = || LoginForm { signing_in: Some("local".into()), saved_focus: Some(7),
        splash_offline_ready: true, ..Default::default() };
    for (standalone, account, preferred, ready) in [
        (false, "local", Some("local"), true), (true, "other", Some("other"), true),
        (true, "local", Some("other"), true), (true, "local", None, true),
        (true, "local", Some("local"), false),
    ] {
        assert!(!initial().can_boot_offline(standalone, account, preferred, ready));
    }
    let mut login = initial();
    login.manual_connection_retry = true;
    assert!(!login.can_boot_offline(true, "local", Some("local"), true));
    login.manual_connection_retry = false;
    login.submitted = true;
    assert!(!login.can_boot_offline(true, "local", Some("local"), true));
    let mut login = initial();
    assert!(login.can_boot_offline(true, "local", Some("LOCAL"), true));
    let failure = crate::offline_ui::ConnectionError {
        account: "local".into(), message: "network".into(), offline_ready: true,
    };
    login.finish_failed_recovery(failure.clone());
    let visit = login.connection_visit().unwrap();
    assert!(!login.enqueue_recovery("local".into(), 7, RecoveryIntent::OneTimeOffline, |cmd| {
        assert!(matches!(cmd, Command::StartOffline { account } if account == "local"));
        false
    }));
    assert_eq!(login.connection_visit(), Some(visit));
    assert_eq!(login.offline_once, OfflineOnce::Normal);
    assert!(login.signing_in.is_none() && !login.loading_offline);
    assert!(!login.admit_event(&client::Event::LoggedIn { steam_id: 7, account: "local".into() }));
    assert!(login.enqueue_recovery("local".into(), 7, RecoveryIntent::OneTimeOffline,
        |cmd| matches!(cmd, Command::StartOffline { account } if account == "local")));
    assert!(login.connection_error.is_none());
    assert!(!login.can_boot_offline(true, "local", Some("local"), true));
}

#[cfg(test)]
#[test]
fn w32_login_recovery_picker_and_fifo_do_not_publish_a_rejected_or_old_attempt() {
    use client::{Event, Link};
    let mut form = LoginForm::default();
    form.toggle_offline();
    assert!(!form.accept_saved_pick("first".into(), 7, None, false, |_, _| false,
        |_| panic!("invalid cache must not send")));
    assert!(form.offline_picker() && form.signing_in.is_none());
    assert!(!form.accept_saved_pick("first".into(), 7, None, false, |_, _| true, |cmd| {
        assert!(matches!(cmd, Command::StartOffline { account } if account == "first"));
        false
    }));
    assert!(form.offline_picker() && form.signing_in.is_none());
    assert_eq!(form.saved_focus, Some(7));
    form.toggle_offline();
    assert!(form.accept_saved_pick("second".into(), 8, Some("first"), true,
        |_, _| panic!("different account must not inherit offline mode"),
        |cmd| matches!(cmd, Command::LoginSaved { account } if account == "second")));
    let current = Event::LoggedIn { steam_id: 8, account: "second".into() };
    let old = Event::LoggedIn { steam_id: 7, account: "first".into() };
    assert!(!form.admit_event(&old));
    assert!(!form.admit_event(&current));
    assert!(!form.admit_event(&Event::Link(Link::Offline)));
    assert!(!form.admit_event(&Event::LoginFailed("No saved login for first".into())));
    assert!(form.admit_event(&Event::Connecting));
    assert!(!form.admit_event(&old));
    assert!(form.admit_event(&current));
}
