//! Account notification targets from the existing SteamNotification service.
//! No local defaults, email flags, or guessed channel meanings are authoritative.
//! The separate UserAccount email option actor shares only the existing queue/lifecycle.
mod email;
pub use email::{ConfirmedEmailOptionChange, EmailOption, EmailOptionsAvailability,
    EmailOptionsError, EmailOptionsResult, EmailOptionsSnapshot, EmailOptionsState, EmailOptionsWatch};

use model::SteamId;
use net::{Connection, Packet, eresult};
use proto::webui::{
    CSteamNotificationGetPreferencesRequest, CSteamNotificationGetPreferencesResponse,
    CSteamNotificationNotificationsReceivedNotification,
    CSteamNotificationPreferencesUpdatedNotification, CSteamNotificationSetPreferencesRequest,
    CSteamNotificationSetPreferencesResponse, SteamNotificationData, SteamNotificationPreference,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}},
};
use tokio::sync::{oneshot, watch};

const GET: &str = "SteamNotification.GetPreferences#1";
const SET: &str = "SteamNotification.SetPreferences#1";
const MAX_WIRE: usize = 64 * 1024;
const MAX_ROWS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotificationPreference {
    pub notification_type: i32,
    /// Opaque bitmask from Steam. This field is not an email subscription.
    pub notification_targets: u32,
}

/// Verified SteamNotification account delivery targets. "Feed" is the Steam
/// notification inbox (shown as Push Notifications on some gamepad locales),
/// not a mobile OS push permission. Email uses a different service and is
/// intentionally not writable here, even if its bit appears in this mask.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum NotificationDelivery {
    Feed = 0x01,
    Mobile = 0x02,
    Popup = 0x08,
}

impl NotificationDelivery {
    pub fn enabled(self, mask: u32) -> bool { mask & self as u32 != 0 }

    pub fn linked_feed(self, mask: u32) -> bool {
        self == Self::Feed && (Self::Popup.enabled(mask) || Self::Mobile.enabled(mask))
    }

    fn from_bit(bit: u32) -> Option<Self> {
        match bit {
            0x01 => Some(Self::Feed),
            0x02 => Some(Self::Mobile),
            0x08 => Some(Self::Popup),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NotificationPreferencesSnapshot {
    scope: Scope,
    rows: Arc<[NotificationPreference]>,
    witness: Weak<()>,
}

impl NotificationPreferencesSnapshot {
    pub fn owner(&self) -> SteamId {
        self.scope.owner
    }

    pub fn login_epoch(&self) -> u64 {
        self.scope.epoch
    }

    /// Check against the current UI login before displaying or editing.
    pub fn is_current(&self, owner: SteamId, login_epoch: u64) -> bool {
        self.scope.belongs(owner, login_epoch) && self.witness.strong_count() != 0
    }

    pub fn preferences(&self) -> &[NotificationPreference] {
        &self.rows
    }
}

/// A revocable receipt for account popup presentation only. Holding it
/// never owns the actor's lifetime or authorizes an inbox operation.
#[derive(Clone, Debug)]
pub struct NotificationPopupProof {
    scope: Scope,
    witness: Weak<()>,
}

impl NotificationPopupProof {
    pub fn is_current(&self, owner: SteamId, login_epoch: u64) -> bool {
        self.scope.belongs(owner, login_epoch) && self.witness.strong_count() != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationPreferencesError {
    NotCurrent,
    Busy,
    StaleSnapshot,
    ReadUnavailable,
    /// A write was not confirmed. Do not retry it automatically.
    WriteUnconfirmed,
    ReadbackMismatch,
}

#[derive(Clone, Debug)]
pub enum NotificationPreferencesState {
    Loading,
    Ready(NotificationPreferencesSnapshot),
    Unavailable(NotificationPreferencesError),
}

pub type NotificationPreferenceResult =
    Result<NotificationPreferencesSnapshot, NotificationPreferencesError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Scope {
    owner: SteamId,
    epoch: u64,
    transport: u64,
}

impl Scope {
    pub(super) fn new(owner: SteamId, epoch: u64, transport: u64, live: bool) -> Option<Self> {
        (live && owner != 0 && epoch != 0).then_some(Self { owner, epoch, transport })
    }

    fn belongs(self, owner: SteamId, epoch: u64) -> bool {
        self.owner == owner && self.epoch == epoch
    }

    fn uses(self, conn: &Connection) -> bool {
        conn.steam_id() == self.owner && conn.is_logged_on() && !conn.is_closed()
    }

    fn accepts_sender(self, packet: &Packet) -> bool {
        packet.header.steamid.is_none_or(|sender| sender == 0 || sender == self.owner)
    }
}

enum Intent {
    Email(email::Intent),
    Watch {
        owner: SteamId,
        epoch: u64,
        view: watch::Sender<NotificationPreferencesState>,
    },
    Set {
        snapshot: NotificationPreferencesSnapshot,
        edit: TargetEdit,
        reply: oneshot::Sender<NotificationPreferenceResult>,
    },
}

/// Internal, one-use envelope. Cloning a Command cannot replay a write.
#[doc(hidden)]
#[derive(Clone)]
pub struct NotificationPreferencesRequest(Arc<Mutex<Option<Intent>>>);

impl NotificationPreferencesRequest {
    pub(crate) fn watch(
        owner: SteamId,
        epoch: u64,
    ) -> Option<(Self, watch::Receiver<NotificationPreferencesState>)> {
        if owner == 0 || epoch == 0 {
            return None;
        }
        let (view, rx) = watch::channel(NotificationPreferencesState::Loading);
        Some((Self::new(Intent::Watch { owner, epoch, view }), rx))
    }

    pub(crate) fn set(
        snapshot: &NotificationPreferencesSnapshot,
        notification_type: i32,
        target_bit: u32,
        enabled: bool,
    ) -> Option<(Self, oneshot::Receiver<NotificationPreferenceResult>)> {
        let edit = TargetEdit { notification_type, target_bit, enabled };
        if !snapshot.is_current(snapshot.owner(), snapshot.login_epoch()) {
            return None;
        }
        edit.changed_mask(&snapshot.rows)?;
        let (reply, rx) = oneshot::channel();
        Some((Self::new(Intent::Set { snapshot: snapshot.clone(), edit, reply }), rx))
    }

    pub(crate) fn email_watch(state: &crate::State) -> Option<(Self, EmailOptionsWatch)> {
        let (intent, view) = email::watch(state)?;
        Some((Self::new(Intent::Email(intent)), view))
    }

    pub(crate) fn email_set(confirmed: ConfirmedEmailOptionChange) -> (Self, oneshot::Receiver<EmailOptionsResult>) {
        let (intent, reply) = email::set(confirmed);
        (Self::new(Intent::Email(intent)), reply)
    }

    fn new(intent: Intent) -> Self {
        Self(Arc::new(Mutex::new(Some(intent))))
    }

    fn take(&self) -> Option<Intent> {
        self.0.lock().ok()?.take()
    }

    pub(super) fn reject(self) {
        if let Some(intent) = self.take() {
            reject(intent, NotificationPreferencesError::NotCurrent);
        }
    }
}

fn reject(intent: Intent, reason: NotificationPreferencesError) {
    match intent {
        Intent::Email(intent) => email::reject(intent, EmailOptionsError::NotCurrent),
        Intent::Watch { view, .. } => {
            view.send_replace(NotificationPreferencesState::Unavailable(reason));
        }
        Intent::Set { reply, .. } => {
            let _ = reply.send(Err(reason));
        }
    }
}

#[derive(Clone, Copy)]
struct TargetEdit {
    notification_type: i32,
    target_bit: u32,
    enabled: bool,
}

impl TargetEdit {
    fn changed_mask(self, rows: &[NotificationPreference]) -> Option<u32> {
        let target = NotificationDelivery::from_bit(self.target_bit)?;
        let current = self.mask(rows)?;
        if target.enabled(current) == self.enabled || target.linked_feed(current) {
            return None;
        }
        let mut next = if self.enabled { current | self.target_bit } else { current & !self.target_bit };
        if self.enabled && matches!(target, NotificationDelivery::Popup | NotificationDelivery::Mobile) {
            // Official Settings treats Feed as a prerequisite of Popup/Mobile.
            // Do not touch delivery bits outside this explicit dependency.
            next |= NotificationDelivery::Feed as u32;
        }
        Some(next)
    }

    fn mask(self, rows: &[NotificationPreference]) -> Option<u32> {
        rows.iter()
            .find(|p| p.notification_type == self.notification_type)
            .map(|p| p.notification_targets)
    }
}

fn rows(raw: Vec<SteamNotificationPreference>) -> Option<Vec<NotificationPreference>> {
    if raw.len() > MAX_ROWS {
        return None;
    }
    let mut rows = raw.into_iter()
        .map(|row| Some(NotificationPreference {
            notification_type: row.notification_type?,
            notification_targets: row.notification_targets?,
        }))
        .collect::<Option<Vec<_>>>()?;
    rows.sort_unstable_by_key(|row| row.notification_type);
    if rows.windows(2).any(|pair| pair[0].notification_type == pair[1].notification_type) {
        return None;
    }
    Some(rows)
}

async fn read(conn: Connection, scope: Scope) -> Result<Vec<NotificationPreference>, NotificationPreferencesError> {
    use NotificationPreferencesError::ReadUnavailable;
    if !scope.uses(&conn) {
        return Err(ReadUnavailable);
    }
    let request = CSteamNotificationGetPreferencesRequest {};
    let packet = conn.call_packet(GET, &request).await.map_err(|_| ReadUnavailable)?;
    if packet.header.eresult != Some(eresult::OK) || !scope.accepts_sender(&packet) || packet.body.len() > MAX_WIRE {
        return Err(ReadUnavailable);
    }
    let reply: CSteamNotificationGetPreferencesResponse = packet.body().map_err(|_| ReadUnavailable)?;
    rows(reply.preferences).ok_or(ReadUnavailable)
}

/// Same first-poll issue boundary as the email actor. No await between
/// the current authority guard and the real SET call.
fn begin_issue(connected: bool, observing: bool, send: &AtomicBool, issued: &AtomicBool)
    -> Result<(), NotificationPreferencesError>
{
    use NotificationPreferencesError::{NotCurrent, StaleSnapshot};
    if !connected || !observing { return Err(NotCurrent); }
    if !send.load(Ordering::Acquire) { return Err(StaleSnapshot); }
    issued.store(true, Ordering::Release);
    Ok(())
}

async fn write(conn: Connection, scope: Scope, updated: Vec<NotificationPreference>,
    send: &AtomicBool, issued: &AtomicBool, view: &watch::Sender<NotificationPreferencesState>)
    -> Result<(), NotificationPreferencesError>
{
    use NotificationPreferencesError::WriteUnconfirmed;
    let request = CSteamNotificationSetPreferencesRequest {
        preferences: updated.into_iter()
            .map(|p| SteamNotificationPreference {
                notification_type: Some(p.notification_type),
                notification_targets: Some(p.notification_targets),
            })
            .collect(),
    };
    begin_issue(scope.uses(&conn), !view.is_closed(), send, issued)?;
    let packet = conn.call_packet(SET, &request).await.map_err(|_| WriteUnconfirmed)?;
    if packet.header.eresult != Some(eresult::OK) || !scope.accepts_sender(&packet) || packet.body.len() > MAX_WIRE {
        return Err(WriteUnconfirmed);
    }
    let _: CSteamNotificationSetPreferencesResponse = packet.body().map_err(|_| WriteUnconfirmed)?;
    Ok(())
}

pub(super) enum JobResult {
    Email(email::Next),
    Read(Result<Vec<NotificationPreference>, NotificationPreferencesError>),
    Preflight(Result<Vec<NotificationPreference>, NotificationPreferencesError>),
    Write(Result<(), NotificationPreferencesError>),
}

type Job = Pin<Box<dyn Future<Output = JobResult> + Send>>;

struct PendingWrite {
    before: Arc<[NotificationPreference]>,
    edit: TargetEdit,
    expected_mask: u32,
    issued: Arc<AtomicBool>,
    reply: oneshot::Sender<NotificationPreferenceResult>,
}

impl PendingWrite {
    fn retirement_error(&self, before_issue: NotificationPreferencesError) -> NotificationPreferencesError {
        if self.issued.load(Ordering::Acquire) {
            NotificationPreferencesError::WriteUnconfirmed
        } else {
            before_issue
        }
    }

    /// Re-read before SET so a later account/service update cannot silently
    /// reuse a previously rendered mask. The service has no atomic revision.
    fn read_for_write(&self, current: &[NotificationPreference]) -> Option<Vec<NotificationPreference>> {
        if self.reply.is_closed() || current != &*self.before {
            return None;
        }
        let mut changed = current.to_vec();
        let row = changed.iter_mut().find(|row| row.notification_type == self.edit.notification_type)?;
        row.notification_targets = self.expected_mask;
        Some(changed)
    }
}

#[derive(Default)]
pub(super) struct Gate {
    email: email::Gate,
    scope: Option<Scope>,
    view: Option<watch::Sender<NotificationPreferencesState>>,
    current: Option<(Arc<()>, NotificationPreferencesSnapshot)>,
    job: Option<Job>,
    write: Option<PendingWrite>,
    /// A push received after starting the current read supersedes that read.
    dirty: bool,
    /// A push can arrive after preflight but before the actor first polls SET.
    unsent_write: Option<Arc<AtomicBool>>,
    // Same authenticated account, independently of any preferences watch
    // and independently of the transport's read/write revocation.
    previews: crate::notify::PreviewHistory,
    // Independent of Feed and its own refresh ticket. The desktop queue
    // only holds weak receipts from the matching popup preference revision.
    preview_revision: Option<(Scope, Arc<()>)>,
}

impl Gate {
    pub(super) fn retire(&mut self) {
        self.email.retire();
        self.retire_delivery();
    }

    fn retire_delivery(&mut self) {
        use NotificationPreferencesError::NotCurrent;
        self.scope = None;
        self.preview_revision = None;
        if let Some(send) = self.unsent_write.take() {
            send.store(false, Ordering::Release);
        }
        self.current = None;
        self.job = None;
        self.dirty = false;
        let reason = self.write.as_ref().map_or(NotCurrent, |pending| pending.retirement_error(NotCurrent));
        self.finish_write(Err(reason));
        if let Some(view) = self.view.take() {
            view.send_replace(NotificationPreferencesState::Unavailable(reason));
        }
    }

    pub(super) fn submit(
        &mut self,
        request: NotificationPreferencesRequest,
        live: Option<Scope>,
        conn: &Connection,
    ) {
        use NotificationPreferencesError::{Busy, NotCurrent, StaleSnapshot};
        let Some(intent) = request.take() else { return };
        let intent = match intent {
            Intent::Email(intent) => { self.email.submit(intent, live, conn); return; }
            delivery => delivery,
        };
        let Some(scope) = live.filter(|scope| scope.uses(conn)) else {
            self.retire();
            reject(intent, NotCurrent);
            return;
        };
        if self.scope.is_some() && self.scope != Some(scope) {
            self.retire_delivery();
        }
        match intent {
            Intent::Email(_) => unreachable!("email submitted separately"),
            Intent::Watch { owner, epoch, view } => {
                if !scope.belongs(owner, epoch) || view.is_closed() {
                    view.send_replace(NotificationPreferencesState::Unavailable(NotCurrent));
                } else if self.write.is_some() {
                    view.send_replace(NotificationPreferencesState::Unavailable(Busy));
                } else {
                    self.retire_delivery();
                    self.scope = Some(scope);
                    self.view = Some(view);
                    self.start_read(scope, conn, false);
                }
            }
            Intent::Set { snapshot, edit, reply } => {
                if reply.is_closed() {
                    return;
                }
                if !scope.belongs(snapshot.owner(), snapshot.login_epoch())
                    || !self.observing() || self.scope != Some(scope)
                {
                    let _ = reply.send(Err(NotCurrent));
                    return;
                }
                if self.job.is_some() || self.write.is_some() {
                    let _ = reply.send(Err(Busy));
                    return;
                }
                let Some(current) = self.current_snapshot(&snapshot, scope) else {
                    let _ = reply.send(Err(StaleSnapshot));
                    return;
                };
                let Some(expected_mask) = edit.changed_mask(&current.rows) else {
                    let _ = reply.send(Err(StaleSnapshot));
                    return;
                };
                self.write = Some(PendingWrite { before: current.rows.clone(), edit, expected_mask, issued: Arc::new(AtomicBool::new(false)), reply });
                self.invalidate();
                self.start_read(scope, conn, true);
            }
        }
    }

    fn current_snapshot(&self, offered: &NotificationPreferencesSnapshot, scope: Scope) -> Option<&NotificationPreferencesSnapshot> {
        let (token, actual) = self.current.as_ref()?;
        (offered.scope == scope && actual.scope == scope
            && Weak::ptr_eq(&offered.witness, &Arc::downgrade(token))).then_some(actual)
    }

    pub(super) async fn next(&mut self) -> JobResult {
        let job = &mut self.job;
        let email = &mut self.email;
        // Separate, nonblocking jobs; neither requires retiring the other's view.
        tokio::select! {
            result = async { match job.as_mut() {
                Some(job) => job.await,
                None => std::future::pending::<JobResult>().await,
            }} => result,
            result = email.next() => JobResult::Email(result),
        }
    }

    pub(super) fn complete(&mut self, done: JobResult, live: Option<Scope>, conn: &Connection) {
        use NotificationPreferencesError::{ReadbackMismatch, WriteUnconfirmed};
        let done = match done {
            JobResult::Email(next) => {
                self.email.complete(next, live.filter(|scope| scope.uses(conn)));
                return;
            }
            delivery => delivery,
        };
        self.job = None;
        let Some(scope) = live.filter(|scope| self.scope == Some(*scope) && scope.uses(conn)) else {
            self.retire_delivery();
            return;
        };
        match done {
            JobResult::Email(_) => unreachable!("email completed separately"),
            JobResult::Preflight(rows) => {
                if let Some((changed, view, issued)) = self.complete_preflight(scope, rows) {
                    let conn = conn.clone();
                    let send = Arc::new(AtomicBool::new(true));
                    self.unsent_write = Some(send.clone());
                    self.job = Some(Box::pin(async move {
                        JobResult::Write(write(conn, scope, changed, &send, &issued, &view).await)
                    }));
                } else if self.dirty {
                    self.refresh_if_observed(scope, conn);
                }
            }
            JobResult::Write(result) => {
                self.complete_write(result);
                // The SET response has no preferences. Do not echo local
                // requested values as applied or ever resend this write.
                self.refresh_if_observed(scope, conn);
            }
            JobResult::Read(rows) => {
                if self.dirty {
                    let reason = self.write.as_ref().map_or(WriteUnconfirmed, |pending|
                        pending.retirement_error(NotificationPreferencesError::StaleSnapshot));
                    self.finish_write(Err(reason));
                    self.refresh_if_observed(scope, conn);
                    return;
                }
                let snapshot = self.publish(scope, rows);
                if let Some(pending) = self.write.as_ref() {
                    let outcome = snapshot.ok_or(WriteUnconfirmed).and_then(|snapshot|
                        if pending.edit.mask(&snapshot.rows) == Some(pending.expected_mask) {
                            Ok(snapshot)
                        } else {
                            Err(ReadbackMismatch)
                        });
                    self.finish_write(outcome);
                }
            }
        }
    }

    /// The authoritative preflight result determines the reply; a
    /// superseding push or closed visit cannot authorize a SET.
    fn complete_preflight(&mut self, scope: Scope,
        rows: Result<Vec<NotificationPreference>, NotificationPreferencesError>)
        -> Option<(Vec<NotificationPreference>, watch::Sender<NotificationPreferencesState>, Arc<AtomicBool>)>
    {
        use NotificationPreferencesError::{NotCurrent, StaleSnapshot};
        let admitted = if !self.observing() {
            Err(NotCurrent)
        } else {
            match &rows {
                Err(reason) => Err(*reason),
                Ok(_) if self.dirty => Err(StaleSnapshot),
                Ok(current) => self.write.as_ref().and_then(|pending|
                    pending.read_for_write(current).map(|changed| (changed, pending.issued.clone())))
                    .ok_or(StaleSnapshot),
            }
        };
        match admitted {
            Ok((changed, issued)) => Some((changed, self.view.as_ref()?.clone(), issued)),
            Err(reason) => {
                self.finish_write(Err(reason));
                if !self.dirty && self.observing() { self.publish(scope, rows); }
                None
            }
        }
    }

    fn complete_write(&mut self, result: Result<(), NotificationPreferencesError>) {
        self.unsent_write = None;
        if let Err(reason) = result {
            let reason = self.write.as_ref().map_or(reason, |pending| pending.retirement_error(reason));
            self.finish_write(Err(reason));
        }
    }

    /// A push is a preview on the actor's currently authenticated CM only.
    /// Returning true asks the caller to fetch the authoritative inbox even
    /// when every push row was a duplicate or already read.
    pub(super) fn receive_push(
        &mut self, packet: &Packet, live: Option<Scope>, conn: &Connection, sink: &crate::Sink,
    ) -> Result<bool, crate::Error> {
        let Some(scope) = live.filter(|scope| scope.uses(conn) && scope.accepts_sender(packet)) else {
            return Ok(false);
        };
        if packet.header.eresult.is_some_and(|r| r != eresult::OK) {
            return Ok(false);
        }
        let push: CSteamNotificationNotificationsReceivedNotification = packet.body()?;
        Ok(self.dispatch_authenticated_push(scope, &push.notifications, sink))
    }

    fn dispatch_authenticated_push(
        &mut self,
        scope: Scope,
        notifications: &[SteamNotificationData],
        sink: &crate::Sink,
    ) -> bool {
        // The readback belongs to one authenticated owner, login and transport.
        // Never reuse a previous scope's account preferences or start a new read here.
        let preferences = self.current.as_ref().and_then(|(_, snapshot)| {
            (self.scope == Some(scope) && snapshot.scope == scope).then_some(snapshot.rows.as_ref())
        });
        let pending_popup = self.write.as_ref().filter(|write|
            self.scope == Some(scope)
                && write.edit.target_bit == NotificationDelivery::Popup as u32)
            .map(|write| write.edit.notification_type);
        let rows = self.previews.popup_previews(scope.owner, notifications, |kind| {
            // A push racing a local Popup edit is not confirmed readback.
            // Consume its receipt without showing it or changing the Feed.
            if pending_popup == Some(kind) { return Some(0); }
            let preferences = preferences?;
            let index = preferences.binary_search_by_key(&kind, |row| row.notification_type).ok()?;
            Some(preferences[index].notification_targets)
        });
        if self.preview_revision.as_ref().is_none_or(|(current, _)| *current != scope) {
            self.preview_revision = Some((scope, Arc::new(())));
        }
        if let Some((_, witness)) = self.preview_revision.as_ref().filter(|_| !rows.is_empty()) {
            let proof = NotificationPopupProof { scope, witness: Arc::downgrade(witness) };
            sink(crate::Event::NotificationPopupOffer { proof, rows });
        }
        // Even Feed-only, read or duplicate pushes still request the original inbox refresh.
        true
    }

    pub(super) fn preferences_updated(&mut self, packet: &Packet, live: Option<Scope>, conn: &Connection) -> bool {
        let Some(scope) = live.filter(|scope| scope.uses(conn) && (
            self.scope == Some(*scope)
                || self.preview_revision.as_ref().is_some_and(|(current, _)| current == scope))) else {
            return false;
        };
        if !scope.accepts_sender(packet) || packet.header.eresult.is_some_and(|r| r != eresult::OK)
            || packet.body.len() > MAX_WIRE
            || packet.body::<CSteamNotificationPreferencesUpdatedNotification>().is_err()
        {
            return false;
        }
        // An authenticated hint revokes queued/presented old offers even
        // without a Settings watcher. Wake a renderer which still holds one.
        let revoked = self.preview_revision.take().is_some_and(|(_, witness)| Arc::weak_count(&witness) != 0);
        if self.scope != Some(scope) { return revoked; }
        // The partial hint is invalidation, not a new authoritative table.
        self.invalidate();
        if self.job.is_some() {
            self.dirty = true;
        } else {
            self.refresh_if_observed(scope, conn);
        }
        revoked
    }

    fn observing(&self) -> bool {
        self.view.as_ref().is_some_and(|view| !view.is_closed())
    }

    fn invalidate(&mut self) {
        self.preview_revision = None;
        if let Some(send) = self.unsent_write.take() {
            send.store(false, Ordering::Release);
        }
        self.current = None;
        if let Some(view) = &self.view {
            view.send_replace(NotificationPreferencesState::Loading);
        }
    }

    fn refresh_if_observed(&mut self, scope: Scope, conn: &Connection) {
        if self.observing() || self.write.is_some() {
            self.start_read(scope, conn, false);
        }
    }

    fn start_read(&mut self, scope: Scope, conn: &Connection, preflight: bool) {
        let conn = conn.clone();
        self.dirty = false;
        self.job = Some(Box::pin(async move {
            let result = read(conn, scope).await;
            if preflight { JobResult::Preflight(result) } else { JobResult::Read(result) }
        }));
    }

    fn publish(
        &mut self,
        scope: Scope,
        result: Result<Vec<NotificationPreference>, NotificationPreferencesError>,
    ) -> Option<NotificationPreferencesSnapshot> {
        self.current = None;
        // A newly authoritative read cannot inherit offers made using the
        // old table or a fallback wire bit while readback was unavailable.
        self.preview_revision = None;
        let view = self.view.as_ref()?;
        let rows = match result {
            Ok(rows) => rows,
            Err(reason) => {
                view.send_replace(NotificationPreferencesState::Unavailable(reason));
                return None;
            }
        };
        let token = Arc::new(());
        let snapshot = NotificationPreferencesSnapshot {
            scope,
            rows: rows.into(),
            witness: Arc::downgrade(&token),
        };
        self.current = Some((token, snapshot.clone()));
        view.send_replace(NotificationPreferencesState::Ready(snapshot.clone()));
        Some(snapshot)
    }

    fn finish_write(&mut self, outcome: NotificationPreferenceResult) {
        if let Some(write) = self.write.take() {
            let _ = write.reply.send(outcome);
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.retire();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_email_envelope_one_use_is_separate_from_delivery() {
        let mut state=crate::State::default();
        state.apply(&crate::Event::LoggedIn { steam_id:7,account:"fixture".into() });
        state.apply(&crate::Event::LaunchEpoch { owner:7,epoch:9 });
        state.apply(&crate::Event::Link(crate::Link::Online));
        let (request, view)=NotificationPreferencesRequest::email_watch(&state).unwrap();
        assert!(matches!(request.clone().take(),Some(Intent::Email(_))));
        assert!(request.take().is_none());
        drop(view);
        let (request, _view)=NotificationPreferencesRequest::watch(7,9).unwrap();
        assert!(matches!(request.take(),Some(Intent::Watch { .. })));
        assert!(request.take().is_none());
        let (_gate,watch,state,_scope)=email::tests::fixture();
        let EmailOptionsState::Ready(snapshot)=watch.state(&state) else { panic!("current self readback") };
        let confirmed=snapshot.confirm_change(&state,EmailOption::WishlistSales,true).unwrap();
        let (request,_reply)=NotificationPreferencesRequest::email_set(confirmed);
        assert!(matches!(request.clone().take(),Some(Intent::Email(_))));
        assert!(request.take().is_none());
    }

    #[tokio::test]
    async fn w52_email_slow_job_does_not_block_delivery_or_reverse() {
        let mut gate=Gate::default();
        gate.email=email::tests::pending_job(false);
        gate.job=Some(Box::pin(async{JobResult::Read(Ok(vec![]))}));
        assert!(matches!(tokio::time::timeout(std::time::Duration::from_secs(1),gate.next()).await,
            Ok(JobResult::Read(Ok(rows))) if rows.is_empty()));
        gate.email=email::tests::pending_job(true);
        gate.job=Some(Box::pin(std::future::pending()));
        assert!(matches!(tokio::time::timeout(std::time::Duration::from_secs(1),gate.next()).await,
            Ok(JobResult::Email(_))));
    }

    fn wire(kind: Option<i32>, targets: Option<u32>) -> SteamNotificationPreference {
        SteamNotificationPreference { notification_type: kind, notification_targets: targets }
    }

    #[test]
    fn w52_retired_transport_cannot_deliver_an_achievement_poll_with_the_same_since() {
        use super::super::{achievement_reads, login_events::LoginEvents};
        use crate::{Event, Sink};

        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| { let _ = tx.send(event); });
        let mut reads = achievement_reads::Reads::default();
        let first = LoginEvents::new(&sink);
        let stale = reads.begin(42, "english", true, &first.chat);
        drop(first);
        let second = LoginEvents::new(&sink);
        let live = reads.begin(42, "english", true, &second.chat);
        let receipt = || Event::AchievementUnlocks { app_id: 42, since: 18, achievements: Vec::new() };

        stale(receipt());
        assert!(rx.try_recv().is_err());
        live(receipt());
        assert!(matches!(rx.try_recv(), Ok(Event::AchievementUnlocks { app_id: 42, since: 18, .. })));
    }

    fn pushed(id: u64, kind: i32, targets: Option<u32>) -> SteamNotificationData {
        SteamNotificationData {
            notification_id: Some(id),
            notification_type: Some(kind),
            notification_targets: targets,
            ..Default::default()
        }
    }

    fn preview_ids(rx: &std::sync::mpsc::Receiver<crate::Event>) -> Vec<u64> {
        match rx.try_recv() {
            Ok(crate::Event::NotificationPopupOffer { rows, .. }) => rows.iter().map(|row| row.id).collect(),
            Err(std::sync::mpsc::TryRecvError::Empty) => Vec::new(),
            _ => panic!("push preview must not publish other events"),
        }
    }

    #[test]
    fn w52_account_popup_only_uses_exact_owner_epoch_and_transport_readback() {
        let original = Scope::new(7, 2, 0, true).unwrap();
        for (live, expected) in [
            (original, 102),
            (Scope::new(8, 2, 0, true).unwrap(), 101),
            (Scope::new(7, 3, 0, true).unwrap(), 101),
            (Scope::new(7, 2, 1, true).unwrap(), 101),
        ] {
            let (view, _rx) = watch::channel(NotificationPreferencesState::Loading);
            let (tx, received) = std::sync::mpsc::channel();
            let sink: crate::Sink = Arc::new(move |event| tx.send(event).unwrap());
            let mut gate = Gate::default();
            gate.scope = Some(original);
            gate.view = Some(view);
            gate.publish(original, Ok(rows(vec![
                wire(Some(6), Some(0x01)),
                wire(Some(8), Some(0x09)),
            ]).unwrap())).unwrap();

            let batch = [
                pushed(101, 6, Some(0x09)),
                pushed(102, 8, Some(0x01)),
                pushed(103, 99, None),
            ];
            assert!(gate.dispatch_authenticated_push(live, &batch, &sink));
            assert_eq!(preview_ids(&received), [expected], "{live:?}");
            assert!(gate.dispatch_authenticated_push(live, &batch, &sink));
            assert!(preview_ids(&received).is_empty(), "{live:?}: a duplicate still refreshes Feed");
        }
    }

    #[test]
    fn w52_account_popup_invalidation_preserves_feed_and_does_not_replay() {
        let scope = Scope::new(7, 2, 3, true).unwrap();
        let (view, _rx) = watch::channel(NotificationPreferencesState::Loading);
        let (tx, received) = std::sync::mpsc::channel();
        let sink: crate::Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut gate = Gate::default();
        gate.scope = Some(scope);
        gate.view = Some(view);
        gate.publish(scope, Ok(rows(vec![wire(Some(6), Some(0x01))]).unwrap())).unwrap();
        let suppressed = pushed(101, 6, Some(0x09));
        assert!(gate.dispatch_authenticated_push(scope, std::slice::from_ref(&suppressed), &sink));
        assert!(preview_ids(&received).is_empty());
        assert!(!crate::notify::convert(&suppressed).read, "popup denial cannot mark Feed read");

        gate.invalidate();
        let batch = [suppressed, pushed(102, 6, Some(0x09)), pushed(103, 6, None)];
        assert!(gate.dispatch_authenticated_push(scope, &batch, &sink));
        assert_eq!(preview_ids(&received), [102]);
        assert!(gate.dispatch_authenticated_push(scope, &[], &sink));
        assert!(preview_ids(&received).is_empty());
    }

    #[test]
    fn w52_pending_account_popup_is_revoked_without_replaying_feed() {
        let scope = Scope::new(7, 2, 3, true).unwrap();
        let (view, _watch) = watch::channel(NotificationPreferencesState::Loading);
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: crate::Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut gate = Gate::default();
        gate.scope = Some(scope);
        gate.view = Some(view);
        let policy = |targets| vec![NotificationPreference {
            notification_type: 6, notification_targets: targets,
        }];
        gate.publish(scope, Ok(policy(9))).unwrap();
        let old = pushed(101, 6, Some(9));
        gate.dispatch_authenticated_push(scope, std::slice::from_ref(&old), &sink);
        let crate::Event::NotificationPopupOffer { proof: queued, rows } = rx.try_recv().unwrap()
            else { panic!("expected an account presentation offer") };
        assert_eq!(rows[0].id, 101);
        assert!(queued.is_current(7, 2));
        assert!(!queued.is_current(8, 2));
        assert!(!queued.is_current(7, 3));

        let (reply, _reply) = oneshot::channel();
        gate.write = Some(PendingWrite { before: policy(9).into(),
            edit: TargetEdit { notification_type: 6, target_bit: 8, enabled: false },
            expected_mask: 1, issued: Arc::new(AtomicBool::new(false)), reply });
        gate.invalidate();
        assert!(!queued.is_current(7, 2), "queued or already painted proof retires");
        let during_edit = pushed(102, 6, Some(9));
        assert!(gate.dispatch_authenticated_push(scope, std::slice::from_ref(&during_edit), &sink));
        assert!(preview_ids(&rx).is_empty());
        assert!(!crate::notify::convert(&during_edit).read);
        gate.publish(scope, Ok(policy(1))).unwrap();
        gate.finish_write(Err(NotificationPreferencesError::NotCurrent));
        gate.publish(scope, Ok(policy(9))).unwrap();
        assert!(gate.dispatch_authenticated_push(scope, &[old, during_edit], &sink));
        assert!(preview_ids(&rx).is_empty(), "readback cannot resurrect arrivals already consumed");
        gate.dispatch_authenticated_push(scope, &[pushed(103, 6, Some(1))], &sink);
        let crate::Event::NotificationPopupOffer { proof: fresh, rows } = rx.try_recv().unwrap()
            else { panic!("expected newly accepted popup") };
        assert_eq!(rows[0].id, 103);
        assert!(fresh.is_current(7, 2));
        gate.retire();
        assert!(!fresh.is_current(7, 2), "transport retirement revokes presentation without editing Feed");
    }

    #[test]
    fn preference_projection_preserves_zero_and_unknown_bits_and_rejects_ambiguous_rows() {
        let projected = rows(vec![wire(Some(9), Some(0x8000_0002)), wire(Some(3), Some(0))]).unwrap();
        assert_eq!(projected, [
            NotificationPreference { notification_type: 3, notification_targets: 0 },
            NotificationPreference { notification_type: 9, notification_targets: 0x8000_0002 },
        ]);
        assert!(rows(vec![wire(Some(3), None)]).is_none());
        assert!(rows(vec![wire(None, Some(0))]).is_none());
        assert!(rows(vec![wire(Some(9), Some(1)), wire(Some(9), Some(2))]).is_none());
        assert_eq!(rows(Vec::new()), Some(Vec::new()));
    }

    #[test]
    fn preference_write_preflight_requires_the_complete_unmodified_snapshot_and_live_waiter() {
        let before: Arc<[NotificationPreference]> = rows(vec![wire(Some(3), Some(0x8000_0002)), wire(Some(9), Some(8))]).unwrap().into();
        let edit = TargetEdit { notification_type: 3, target_bit: 2, enabled: false };
        let (reply, rx) = oneshot::channel();
        let pending = PendingWrite { before: before.clone(), edit, expected_mask: edit.changed_mask(&before).unwrap(), issued: Arc::new(AtomicBool::new(false)), reply };
        let expected = pending.read_for_write(&before).unwrap();
        assert_eq!(expected[0].notification_targets, 0x8000_0000);
        assert_eq!(expected[1], before[1]);
        assert!(pending.read_for_write(&expected).is_none());
        assert!(pending.read_for_write(&before[..1]).is_none());
        assert!((TargetEdit { target_bit: 3, ..edit }).changed_mask(&before).is_none());
        assert!((TargetEdit { notification_type: 8, ..edit }).changed_mask(&before).is_none());
        drop(rx);
        assert!(pending.read_for_write(&before).is_none());
    }

    #[test]
    fn preference_delivery_requires_feed_and_never_toggles_email_or_unknown_bits() {
        let base = 0x8000_0004;
        let edit = |mask, target_bit, enabled| TargetEdit { notification_type: 9, target_bit, enabled }
            .changed_mask(&[NotificationPreference { notification_type: 9, notification_targets: mask }]);
        assert_eq!(edit(base, 8, true), Some(base | 9));
        assert_eq!(edit(base, 2, true), Some(base | 3));
        assert_eq!(edit(base | 11, 8, false), Some(base | 3));
        assert_eq!(edit(base | 3, 2, false), Some(base | 1));
        assert_eq!(edit(base | 1, 1, false), Some(base));
        assert_eq!(edit(base, 1, true), Some(base | 1));
        assert_eq!(edit(base | 9, 1, false), None);
        assert_eq!(edit(base | 3, 1, false), None);
        assert_eq!(edit(base | 8, 1, true), None);
        assert_eq!(edit(base, 0x04, false), None);
        assert_eq!(edit(base, 0x10, true), None);
        assert_eq!(edit(base, 0x8000_0000, false), None);
        assert_eq!(edit(base, 0, true), None);
    }

    #[test]
    fn w53_delivery_write_issue_boundary_distinguishes_preflight_error_unsent_and_issued_disconnect() {
        use NotificationPreferencesError::{NotCurrent, ReadUnavailable, StaleSnapshot, WriteUnconfirmed};
        let scope = Scope::new(7, 2, 1, true).unwrap();
        let before = || rows(vec![wire(Some(4), Some(0x8000_0000)), wire(Some(9), Some(0))]).unwrap();
        // The real preflight and completion handlers accept synthetic
        // service outcomes, not any connection, account, or packet send.
        let fixture = || {
            let mut gate = Gate::default();
            let (view, watch) = watch::channel(NotificationPreferencesState::Loading);
            gate.scope = Some(scope);
            gate.view = Some(view);
            let old = gate.publish(scope, Ok(before())).unwrap();
            let (request, reply) = NotificationPreferencesRequest::set(&old, 4, 8, true).unwrap();
            let Some(Intent::Set { snapshot, edit, reply: tx }) = request.take() else { panic!("single write") };
            let expected_mask = edit.changed_mask(&snapshot.rows).unwrap();
            gate.write = Some(PendingWrite { before: snapshot.rows, edit, expected_mask,
                issued: Arc::new(AtomicBool::new(false)), reply: tx });
            gate.invalidate();
            assert!(!old.is_current(7, 2));
            (gate, watch, reply)
        };
        let (mut gate, watch, reply) = fixture();
        assert!(gate.complete_preflight(scope, Err(ReadUnavailable)).is_none());
        assert!(matches!(reply.blocking_recv(), Ok(Err(ReadUnavailable))));
        assert!(matches!(&*watch.borrow(), NotificationPreferencesState::Unavailable(ReadUnavailable)));
        assert!(gate.write.is_none() && gate.current.is_none());

        // A real read failure still remains a read failure if a push
        // superseded it; the caller will refresh the observing view.
        let (mut gate, _watch, reply) = fixture();
        gate.dirty = true;
        assert!(gate.complete_preflight(scope, Err(ReadUnavailable)).is_none());
        assert!(matches!(reply.blocking_recv(), Ok(Err(ReadUnavailable))));
        assert!(gate.current.is_none());

        // Changed complete preflight, or a successful but superseded read,
        // is stale, not an issued write.
        for dirty in [false, true] {
            let (mut gate, _watch, reply) = fixture();
            gate.dirty = dirty;
            let observed = if dirty { before() } else { vec![] };
            assert!(gate.complete_preflight(scope, Ok(observed)).is_none());
            assert!(matches!(reply.blocking_recv(), Ok(Err(StaleSnapshot))));
        }
        let (mut gate, watch, reply) = fixture();
        drop(watch);
        assert!(gate.complete_preflight(scope, Ok(before())).is_none());
        assert!(matches!(reply.blocking_recv(), Ok(Err(NotCurrent))));
        assert!(gate.current.is_none());

        for (connected, observing, revoked, expected) in [
            (true, true, true, StaleSnapshot),
            (false, true, false, NotCurrent),
            (true, false, false, NotCurrent),
        ] {
            let (mut gate, watch, reply) = fixture();
            let (changed, _view, issued) = gate.complete_preflight(scope, Ok(before())).unwrap();
            assert_eq!(changed[0].notification_targets, 0x8000_0009);
            assert_eq!(changed[1], before()[1]); // untouched other row
            let send = Arc::new(AtomicBool::new(true));
            gate.unsent_write = Some(send.clone());
            if revoked {
                gate.invalidate(); // same production PreferencesUpdated revocation
                gate.dirty = true;
            }
            if !observing { drop(watch); }
            let result = begin_issue(connected, observing, &send, &issued);
            assert_eq!(result, Err(expected));
            assert!(!issued.load(Ordering::Acquire));
            gate.complete_write(result);
            assert!(matches!(reply.blocking_recv(), Ok(Err(actual)) if actual == expected));
            assert!(gate.write.is_none());
        }

        // A retired preflight, or a SET future never polled, is NotCurrent.
        // Once the actual issue guard succeeds, retirement is WriteUnconfirmed
        // even after the ACK (same pending write still awaits fresh readback).
        for (poll, ack) in [(false, false), (true, false), (true, true)] {
            let (mut gate, watch, reply) = fixture();
            let (_, _, issued) = gate.complete_preflight(scope, Ok(before())).unwrap();
            let send = Arc::new(AtomicBool::new(true));
            gate.unsent_write = Some(send.clone());
            if poll { assert_eq!(begin_issue(true, true, &send, &issued), Ok(())); }
            if ack { gate.complete_write(Ok(())); }
            gate.retire_delivery();
            let expected = if poll { WriteUnconfirmed } else { NotCurrent };
            assert!(matches!(reply.blocking_recv(), Ok(Err(actual)) if actual == expected));
            assert!(matches!(&*watch.borrow(), NotificationPreferencesState::Unavailable(actual) if *actual == expected));
            assert!(gate.write.is_none() && gate.job.is_none() && gate.current.is_none());
        }

        let (mut gate, _watch, reply) = fixture();
        gate.retire_delivery(); // disconnect before even receiving preflight
        assert!(matches!(reply.blocking_recv(), Ok(Err(NotCurrent))));
    }

    #[test]
    fn preference_witness_is_single_use_and_dies_on_refresh_or_same_owner_relogin() {
        let scope = Scope::new(7, 2, 1, true).unwrap();
        let same_owner_new_login = Scope::new(7, 3, 2, true).unwrap();
        let other_owner = Scope::new(8, 2, 1, true).unwrap();
        let make_rows = || rows(vec![wire(Some(4), Some(0))]).unwrap();
        let (view, rx) = watch::channel(NotificationPreferencesState::Loading);
        let mut gate = Gate::default();
        gate.scope = Some(scope);
        gate.view = Some(view);
        let old = gate.publish(scope, Ok(make_rows())).unwrap();
        assert!(old.is_current(7, 2));
        assert!(!old.is_current(8, 2));
        assert!(gate.current_snapshot(&old, other_owner).is_none());
        assert!(gate.current_snapshot(&old, same_owner_new_login).is_none());
        let (request, _response) = NotificationPreferencesRequest::set(&old, 4, 1, true).unwrap();
        assert!(request.clone().take().is_some());
        assert!(request.take().is_none());
        let unsent = Arc::new(AtomicBool::new(true));
        gate.unsent_write = Some(unsent.clone());
        gate.invalidate();
        assert!(!unsent.load(Ordering::Acquire));
        assert!(!old.is_current(7, 2));
        assert!(matches!(&*rx.borrow(), NotificationPreferencesState::Loading));
        let renewed = gate.publish(scope, Ok(make_rows())).unwrap();
        assert!(gate.current_snapshot(&old, scope).is_none());
        assert!(gate.current_snapshot(&renewed, scope).is_some());
        gate.retire();
        assert!(!renewed.is_current(7, 2));
        assert!(matches!(&*rx.borrow(), NotificationPreferencesState::Unavailable(NotificationPreferencesError::NotCurrent)));
    }
}
