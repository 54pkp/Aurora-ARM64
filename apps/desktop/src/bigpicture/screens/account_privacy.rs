//! Explicit Steam per-game account privacy. Local Aurora hiding/privacy and
//! profile-wide game visibility and local network sharing never share this action.
use client::{Client, PrivateAppActorError, PrivateAppChangeResult, PrivateAppReadback,
    PrivateAppViewState, PrivateAppWatch, State};
use egui::Id;
use model::{AppId, SteamId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) struct Scope {
    pub owner: SteamId,
    pub epoch: u64,
    pub app: AppId,
    pub visit: Id,
}

impl Scope {
    pub(in crate::bigpicture) fn current(self, state: &State) -> bool {
        self.owner != 0 && self.epoch != 0 && self.app != 0
            && super::super::identity::viewer(state) == Some(self.owner)
            && state.launch_epoch == self.epoch && state.online()
            && state.has_current_catalog_license(self.app)
            && state.apps.as_ref().and_then(|apps| apps.get(&self.app))
                .is_some_and(|row| row.app_id == self.app && row.kind.eq_ignore_ascii_case("game")
                    && row.parent.is_none())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) enum Status {
    Unread,
    Loading,
    Ready { private: bool, dlc: usize, mixed: bool },
    Applying,
    Unavailable,
    Expired,
    Busy,
    Failed,
    TimedOut,
    Rejected,
    MissingProof,
    Interrupted,
    Unconfirmed,
    Mismatch,
}

impl Status {
    pub(in crate::bigpicture) fn label(self) -> &'static str {
        self.label_for_lang(i18n::language())
    }
    pub(in crate::bigpicture) fn label_for_lang(self, language: i18n::Lang) -> &'static str {
        use i18n::t;
        match self {
            Self::Unread => t!("Unknown", @lang language),
            Self::Loading => t!("Loading", @lang language),
            Self::Ready { private: true, .. } => t!("Private", @lang language),
            Self::Ready { private: false, .. } => t!("Not marked as private", @lang language),
            Self::Applying => t!("Applying…", @lang language),
            Self::Unavailable => t!("Unavailable", @lang language),
            Self::Expired => t!("Selection expired", @lang language),
            Self::Busy => t!("Busy", @lang language),
            Self::Failed => t!("Failed to read Steam game privacy.", @lang language),
            Self::TimedOut => t!("Request timed out", @lang language),
            Self::Rejected => t!("Steam rejected the privacy request.", @lang language),
            Self::MissingProof => t!("Steam returned no verified game privacy state.", @lang language),
            Self::Interrupted => t!("Connection interrupted", @lang language),
            Self::Unconfirmed => t!("Steam game privacy change unconfirmed. Refresh to check.", @lang language),
            Self::Mismatch => t!("Steam game privacy did not match the requested state. Refresh to check.", @lang language),
        }
    }
}

fn error_status(err: PrivateAppActorError) -> Status {
    use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
    use PrivateAppActorError as E;
    match err {
        E::NotCurrent | E::StaleSnapshot | E::Read(R::ScopeChanged | R::WrongOwner) => Status::Expired,
        E::Busy => Status::Busy,
        E::Read(R::Offline | R::InvalidScope) => Status::Unavailable,
        E::Read(R::Timeout) => Status::TimedOut,
        E::Read(R::Rejected(_)) => Status::Rejected,
        E::Read(R::MissingList | R::Malformed) => Status::MissingProof,
        E::Read(R::Transport) => Status::Interrupted,
        E::Change(C::NotIssued(R::ScopeChanged | R::WrongOwner)) => Status::Expired,
        E::Change(C::NotIssued(R::Offline | R::InvalidScope)) => Status::Unavailable,
        E::Change(C::NotIssued(R::Timeout)) => Status::TimedOut,
        // Once the write may have been issued, a timeout cannot prove that
        // nothing changed. Retire the old proof; only an explicit fresh read
        // can establish the state again.
        E::Change(C::ToggleUnconfirmed(R::Timeout)
            | C::ReadbackUnconfirmed(R::Timeout)) => Status::Unconfirmed,
        E::Change(C::NotIssued(R::Rejected(_)) | C::ToggleUnconfirmed(R::Rejected(_))) =>
            Status::Rejected,
        E::Change(C::ReadbackMismatch) => Status::Mismatch,
        E::Change(_) => Status::Unconfirmed,
    }
}

// The actor's coarse NotCurrent/StaleSnapshot can be issued before Toggle
// or when an in-flight Toggle / independent Get loses its lease. Once this
// panel submitted a change, neither proves the server did not apply it.
// Keep exact typed NotIssued, Busy, Rejected and Mismatch outcomes distinct.
fn pending_error_status(err: PrivateAppActorError) -> Status {
    match err {
        PrivateAppActorError::NotCurrent | PrivateAppActorError::StaleSnapshot => Status::Unconfirmed,
        _ => error_status(err),
    }
}


fn readback_status(read: &PrivateAppReadback, scope: Scope, state: &State) -> Option<Status> {
    if !scope.current(state) || read.owner() != scope.owner || read.login_epoch() != scope.epoch
        || read.app_id() != scope.app || !state.private_app_readback_current(read) { return None; }
    let ids = read.app_ids()?;
    if ids.first() != Some(&scope.app) { return None; }
    let private = read.is_private(scope.app)?;
    let mut mixed = false;
    for &id in ids.get(1..)? { mixed |= read.is_private(id)? != private; }
    Some(Status::Ready { private, dlc: ids.len().checked_sub(1)?, mixed })
}

/// Distinguishes flipping the game's current privacy mark from aligning mixed
/// owned DLC to match the game's already-published state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum ReviewMode {
    Invert,
    AlignDlcToGame,
    Dlc(AppId),
}

/// Only a proven current `Ready` readback can admit a privacy review.
/// Same-value desired state is rejected unless owned DLC is strictly mixed.
pub(in crate::bigpicture) fn review_mode_for_status(
    status: Status,
    desired: bool,
) -> Option<ReviewMode> {
    match status {
        Status::Ready { private, .. } if desired != private => Some(ReviewMode::Invert),
        Status::Ready { private, dlc, mixed: true } if desired == private && dlc > 0 => {
            Some(ReviewMode::AlignDlcToGame)
        }
        _ => None,
    }
}

/// A review can only be executed after the same visible page and a later
/// independent input. It is consumed on attempt, not on success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReviewGate {
    scope: Scope,
    shown_at: u64,
    revision: u64,
    desired: bool,
}

impl ReviewGate {
    fn admits(self, scope: Option<Scope>, frame: u64, revision: u64) -> bool {
        scope == Some(self.scope) && frame > self.shown_at && revision == self.revision
    }
}

/// UI-only position in the parent Properties body, never an operation permit.
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct RootScrollReturn {
    pub opener: Id,
    pub layout: Id,
    pub pos: f32,
    pub target: f32,
}

#[derive(Clone, Copy)]
struct ParentScroll {
    scope: Scope,
    observation: u64,
    status: Status,
    scroll: RootScrollReturn,
}

struct Review {
    gate: ReviewGate,
    mode: ReviewMode,
    readback: PrivateAppReadback,
    opener: Id,
    shown: Status,
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct SyntheticReview {
    gate: ReviewGate,
    mode: ReviewMode,
    opener: Id,
    shown: Status,
}

/// The actor sends the result before publishing the watch's live proof.
struct PendingChange {
    desired: bool,
    dlc: Option<AppId>,
    reply: Option<tokio::sync::oneshot::Receiver<PrivateAppChangeResult>>,
}

fn change_status(desired: bool, observed: Status) -> Status {
    match observed {
        Status::Ready { private, mixed: false, .. } if private == desired => observed,
        Status::Ready { .. } => Status::Mismatch,
        Status::Loading | Status::Applying => Status::Applying,
        other => other,
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct Panel {
    scope: Option<Scope>,
    frame: Option<u64>,
    revision: u64,
    watch: Option<PrivateAppWatch>,
    // Presentation only. A fresh receipt revokes gestures drawn for an old one.
    presentation: Option<PrivateAppReadback>,
    observation: u64,
    dlc_expanded: bool,
    review: Option<Review>,
    pending: Option<PendingChange>,
    fault: Option<Status>,
    review_return: Option<Scope>,
    review_parent_scroll: Option<ParentScroll>,
    cancelled_parent_scroll: Option<(u64, ParentScroll)>,
    #[cfg(test)]
    synthetic_status: Option<(Scope, Status)>,
    #[cfg(test)]
    synthetic_review: Option<SyntheticReview>,
    #[cfg(test)]
    synthetic_confirm_writes: Vec<(Scope, bool, ReviewMode)>,
}

impl Panel {
    fn bump(&mut self) { self.revision = self.revision.wrapping_add(1); }

    pub(in crate::bigpicture) fn retire(&mut self) {
        self.watch = None;
        self.presentation = None;
        self.dlc_expanded = false;
        self.review = None;
        self.pending = None;
        self.fault = None;
        self.review_return = None;
        self.review_parent_scroll = None;
        self.cancelled_parent_scroll = None;
        self.scope = None;
        self.frame = None;
        #[cfg(test)]
        {
            self.synthetic_status = None;
            self.synthetic_review = None;
        }
        self.bump();
    }

    pub(in crate::bigpicture) fn enter(&mut self, scope: Option<Scope>, frame: u64) {
        if self.scope != scope || self.frame.is_some_and(|old| frame < old || frame.saturating_sub(old) > 1) {
            self.retire();
        }
        self.scope = scope;
        self.frame = scope.map(|_| frame);
    }

    pub(in crate::bigpicture) fn revision(&self) -> u64 { self.revision }
    pub(in crate::bigpicture) fn reviewing(&self) -> bool {
        #[cfg(test)]
        if self.synthetic_review.is_some() { return true; }
        self.review.is_some()
    }
    pub(in crate::bigpicture) fn waiting(&self) -> bool {
        self.pending.is_some() || self.watch.as_ref().is_some_and(|w| matches!(w.state(),
            PrivateAppViewState::Loading | PrivateAppViewState::Applying))
    }

    fn fail(&mut self, reason: Status) {
        self.watch = None;
        self.presentation = None;
        self.dlc_expanded = false;
        self.review_parent_scroll = None;
        self.cancelled_parent_scroll = None;
        if let Some(review) = self.review.take() {
            self.review_return = Some(review.gate.scope);
        }
        #[cfg(test)]
        {
            if let Some(review) = self.synthetic_review.take() {
                self.review_return = Some(review.gate.scope);
            }
            self.synthetic_status = None;
        }
        self.pending = None;
        self.fault = Some(reason);
        self.bump();
    }

    /// A vanished review must not strand focus on its retired Confirm/Cancel
    /// controls. Consuming a UI-only return never carries a privacy readback.
    pub(in crate::bigpicture) fn take_review_return(&mut self, scope: Option<Scope>) -> bool {
        let prior = self.review_return.take();
        prior.is_some() && prior == scope && self.scope == scope
    }

    pub(in crate::bigpicture) fn read(&mut self, scope: Scope, client: &Client, state: &State) {
        if self.scope != Some(scope) || !scope.current(state) || self.pending.is_some()
            || self.review.is_some() || self.waiting() { return; }
        // This method is reached only from a real explicit Read/Refresh gesture.
        self.review_return = None;
        self.watch = None;
        self.presentation = None;
        self.dlc_expanded = false;
        self.fault = None;
        self.bump();
        self.watch = client.try_watch_private_app(state, scope.app);
        if self.watch.is_none() { self.fault = Some(Status::Unavailable); }
    }

    fn readback(&self, scope: Scope, state: &State) -> Option<PrivateAppReadback> {
        if self.scope != Some(scope) || self.pending.is_some() || self.fault.is_some() { return None; }
        let PrivateAppViewState::Ready(read) = self.watch.as_ref()?.state() else { return None };
        readback_status(&read, scope, state)?;
        Some(read)
    }

    pub(in crate::bigpicture) fn dlc_expanded(&self) -> bool { self.dlc_expanded }

    pub(in crate::bigpicture) fn toggle_dlc_list(&mut self, scope: Scope, state: &State) {
        if !self.reviewing() && self.readback(scope, state).is_some_and(|read|
            read.app_ids().is_some_and(|ids| ids.len() > 1))
        {
            self.dlc_expanded = !self.dlc_expanded;
            self.bump();
        }
    }

    pub(in crate::bigpicture) fn dlc_rows(&self, scope: Scope, state: &State) -> Vec<(AppId, bool)> {
        let Some(read) = self.readback(scope, state).filter(|_| self.dlc_expanded) else { return Vec::new() };
        let Some(ids) = read.app_ids() else { return Vec::new() };
        // All or nothing: never silently shrink a changed or revoked selection.
        ids.iter().skip(1).map(|&id| Some((id, read.is_private(id)?)))
            .collect::<Option<Vec<_>>>().unwrap_or_default()
    }

    pub(in crate::bigpicture) fn begin_dlc_review(&mut self, scope: Scope, state: &State,
        frame: u64, opener: Id, id: AppId, desired: bool) -> bool {
        if !self.dlc_expanded || self.reviewing() || self.frame != Some(frame) { return false; }
        let Some(readback) = self.readback(scope, state) else { return false };
        if !self.presentation.as_ref().is_some_and(|p| p.same_observation(&readback))
            || id == scope.app || readback.is_private(id) != Some(!desired) { return false; }
        let Some(shown) = readback_status(&readback, scope, state) else { return false };
        self.bump();
        self.review = Some(Review {
            gate: ReviewGate { scope, shown_at: frame, revision: self.revision, desired },
            mode: ReviewMode::Dlc(id), readback, opener, shown,
        });
        true
    }

    /// Publish the same proof as the actionable summary before painting.
    /// The observation changes even when its privacy booleans happen to match.
    fn present_readback(&mut self, read: PrivateAppReadback) {
        if !self.presentation.as_ref().is_some_and(|old| old.same_observation(&read)) {
            self.presentation = Some(read);
            self.observation = self.observation.wrapping_add(1);
            self.dlc_expanded = false;
            self.bump();
        }
    }

    /// Only a real actor result with a fresh current selection is positive.
    /// A queued send or old boolean is never rendered as the applied value.
    pub(in crate::bigpicture) fn status(&mut self, state: &State) -> Status {
        let Some(scope) = self.scope.filter(|s| s.current(state)) else {
            if self.scope.is_some() { self.retire(); }
            return Status::Unavailable;
        };
        if let Some(pending) = self.pending.as_mut() {
            if let Some(reply) = pending.reply.as_mut() {
                match reply.try_recv() {
                    Ok(Ok(_)) => pending.reply = None,
                    Ok(Err(error)) => {
                        let reason = pending_error_status(error);
                        self.fail(reason);
                        return reason;
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        self.fail(Status::Unconfirmed);
                        return Status::Unconfirmed;
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => return Status::Applying,
                }
            }
            // The oneshot alone cannot authorize a value. Wait for the same
            // watch to publish its current owner/epoch/selection witness.
            let mut published = None;
            let observed = match self.watch.as_ref().map(PrivateAppWatch::state) {
                Some(PrivateAppViewState::Ready(read)) => match readback_status(&read, scope, state) {
                    Some(summary) => {
                        let result = match pending.dlc {
                            Some(id) if read.is_private(id) == Some(pending.desired) => summary,
                            Some(_) => Status::Mismatch,
                            None => change_status(pending.desired, summary),
                        };
                        if matches!(result, Status::Ready { .. }) { published = Some(read); }
                        result
                    },
                    None => Status::Unconfirmed,
                },
                Some(PrivateAppViewState::Applying | PrivateAppViewState::Loading) => Status::Applying,
                Some(PrivateAppViewState::Unavailable(error)) => pending_error_status(error),
                None => Status::Unconfirmed,
            };
            let result = observed;
            match result {
                Status::Applying => {}
                Status::Ready { .. } => {
                    self.pending = None;
                    if let Some(read) = published { self.present_readback(read); }
                    self.bump();
                }
                reason => self.fail(reason),
            }
            return result;
        }
        if let Some(fault) = self.fault { return fault; }
        #[cfg(test)]
        if let Some((saved_scope, saved_status)) = self.synthetic_status {
            if saved_scope == scope {
                if self.synthetic_review.is_some_and(|r|
                    r.gate.scope != scope
                        || saved_status != r.shown)
                {
                    self.fail(Status::Expired);
                    return Status::Expired;
                }
                return saved_status;
            }
            self.fail(Status::Expired);
            return Status::Expired;
        }
        match self.watch.as_ref().map(PrivateAppWatch::state) {
            None => Status::Unread,
            Some(PrivateAppViewState::Loading) => Status::Loading,
            Some(PrivateAppViewState::Applying) => Status::Applying,
            Some(PrivateAppViewState::Unavailable(error)) => {
                let reason = error_status(error);
                self.fail(reason);
                reason
            }
            Some(PrivateAppViewState::Ready(read)) => {
                if let Some(status) = readback_status(&read, scope, state) {
                    if self.review.as_ref().is_some_and(|r|
                        status != r.shown || !read.same_observation(&r.readback)
                            || readback_status(&r.readback, scope, state) != Some(r.shown))
                    {
                        self.fail(Status::Expired);
                        return Status::Expired;
                    }
                    self.present_readback(read);
                    status
                } else {
                    self.fail(Status::Expired);
                    Status::Expired
                }
            }
        }
    }

    pub(in crate::bigpicture) fn review_details(&self) -> Option<(bool, usize, Id, ReviewMode)> {
        #[cfg(test)]
        if let Some(r) = self.synthetic_review {
            let Status::Ready { dlc, .. } = r.shown else { return None };
            return Some((r.gate.desired, dlc, r.opener, r.mode));
        }
        let r = self.review.as_ref()?;
        // The actor can revoke the proof after this frame sampled status.
        // Do not display the old desired offer when its lease disappeared.
        if r.readback.app_ids().is_none() { return None; }
        let Status::Ready { dlc, .. } = r.shown else { return None };
        Some((r.gate.desired, dlc, r.opener, r.mode))
    }

    pub(in crate::bigpicture) fn begin_review(&mut self, scope: Scope, state: &State,
        frame: u64, opener: Id, desired: bool) -> bool {
        if self.reviewing() || self.pending.is_some() || self.frame != Some(frame) { return false; }
        #[cfg(test)]
        if let Some((saved_scope, saved_status)) = self.synthetic_status {
            if self.scope != Some(scope) || saved_scope != scope || !scope.current(state)
                || self.fault.is_some()
            {
                return false;
            }
            let Some(mode) = review_mode_for_status(saved_status, desired) else { return false };
            self.bump();
            self.synthetic_review = Some(SyntheticReview {
                gate: ReviewGate { scope, shown_at: frame, revision: self.revision, desired },
                mode, opener, shown: saved_status,
            });
            return true;
        }
        let Some(readback) = self.readback(scope, state) else { return false };
        // Like an individual DLC row, the primary and alignment controls
        // belong to the exact Get observation painted for this gesture.
        // A newer watch value cannot reinterpret a previously shown offer.
        if !self.presentation.as_ref().is_some_and(|p| p.same_observation(&readback)) {
            return false;
        }
        let Some(status) = readback_status(&readback, scope, state) else { return false };
        let Some(mode) = review_mode_for_status(status, desired) else { return false };
        self.bump();
        self.review = Some(Review {
            gate: ReviewGate { scope, shown_at: frame, revision: self.revision, desired },
            mode, readback, opener, shown: status,
        });
        true
    }

    /// Record only after the guarded Properties gesture actually opens a
    /// review. Keep the parent's painted position and in-flight target apart.
    pub(in crate::bigpicture) fn remember_review_parent(
        &mut self, scope: Scope, status: Status, frame: u64, layout: Id, pos: f32, target: f32,
    ) {
        if self.scope != Some(scope) || self.frame != Some(frame)
            || !pos.is_finite() || !target.is_finite() || pos < 0.0 || target < 0.0
        {
            return;
        }
        let Some((desired, _, opener, mode)) = self.review_details() else { return };
        if review_mode_for_status(status, desired) == Some(mode)
            || matches!(mode, ReviewMode::Dlc(_)) && self.review.as_ref().is_some_and(|r| r.shown == status)
        {
            self.review_parent_scroll = Some(ParentScroll {
                scope, status, observation: self.observation, scroll: RootScrollReturn { opener, layout, pos, target },
            });
        }
    }

    fn save_cancelled_parent_scroll(&mut self, opener: Id) {
        let Some((frame, parent)) = self.frame.zip(self.review_parent_scroll.take()) else { return };
        if parent.scroll.opener == opener {
            self.cancelled_parent_scroll = Some((frame, parent));
        }
    }

    pub(in crate::bigpicture) fn has_cancelled_parent_scroll(&self) -> bool {
        self.cancelled_parent_scroll.is_some()
    }

    /// Consume exactly at the next Properties frame. A revoked scope or
    /// changed readback cannot restore either the position or the old opener.
    pub(in crate::bigpicture) fn take_cancelled_parent_scroll(
        &mut self, scope: Option<Scope>, state: &State, frame: u64,
    ) -> Option<RootScrollReturn> {
        let (last_review_frame, parent) = self.cancelled_parent_scroll.take()?;
        if last_review_frame.checked_add(1) != Some(frame)
            || self.scope != scope || scope != Some(parent.scope)
            || self.status(state) != parent.status || self.observation != parent.observation
        {
            return None;
        }
        Some(parent.scroll)
    }

    pub(in crate::bigpicture) fn cancel_review(&mut self) -> Option<Id> {
        #[cfg(test)]
        if let Some(review) = self.synthetic_review.take() {
            self.save_cancelled_parent_scroll(review.opener);
            self.bump();
            return Some(review.opener);
        }
        let opener = self.review.take()?.opener;
        self.save_cancelled_parent_scroll(opener);
        self.bump();
        Some(opener)
    }

    pub(in crate::bigpicture) fn confirm(&mut self, scope: Option<Scope>, state: &State,
        client: &Client, frame: u64, revision: u64) -> bool {
        self.review_parent_scroll = None;
        self.cancelled_parent_scroll = None;
        #[cfg(test)]
        if let Some(review) = self.synthetic_review.take() {
            self.bump();
            let valid_status = self.synthetic_status
                .filter(|(saved_scope, _)| *saved_scope == review.gate.scope)
                .map(|(_, status)| status);
            if self.scope != scope
                || !review.gate.admits(scope, frame, revision)
                || !review.gate.scope.current(state)
                || valid_status != Some(review.shown)
            {
                self.fail(Status::Expired);
                return false;
            }
            self.synthetic_confirm_writes.push((review.gate.scope, review.gate.desired, review.mode));
            return true;
        }
        // Consume before checking/queueing. Duplicate confirmation never
        // retries a timed-out or uncertain native operation.
        let Some(review) = self.review.take() else { return false };
        self.bump();
        if self.scope != scope || !review.gate.admits(scope, frame, revision)
            || !review.gate.scope.current(state)
        {
            self.fail(Status::Expired);
            return false;
        }
        let Some(observed) = readback_status(&review.readback, review.gate.scope, state) else {
            self.fail(Status::Expired);
            return false;
        };
        if observed != review.shown
            || self.readback(review.gate.scope, state)
                .is_none_or(|read| !read.same_observation(&review.readback))
        {
            self.fail(Status::Expired);
            return false;
        }
        let (intent, dlc) = match review.mode {
            ReviewMode::Dlc(id) => (review.readback.confirm_dlc_change(id, review.gate.desired), Some(id)),
            _ => (review.readback.confirm_change(review.gate.desired), None),
        };
        let Some(intent) = intent else {
            self.fail(Status::Expired); return false;
        };
        let Some(reply) = client.try_set_private_app_confirmed(state, intent) else {
            self.fail(Status::Unavailable); return false;
        };
        self.pending = Some(PendingChange { desired: review.gate.desired, dlc, reply: Some(reply) });
        true
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn inject_test_status(&mut self, scope: Scope, status: Status) {
        self.fault = None;
        self.synthetic_status = Some((scope, status));
        self.bump();
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn inject_test_pending_error(
        &mut self,
        desired: bool,
        error: PrivateAppActorError,
    ) {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.pending = Some(PendingChange { desired, dlc: None, reply: Some(receive) });
        assert!(send.send(Err(error)).is_ok());
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn take_test_confirm_writes(&mut self) -> Vec<(Scope, bool, ReviewMode)> {
        std::mem::take(&mut self.synthetic_confirm_writes)
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn apply_test_readback_outcome(
        &mut self,
        scope: Scope,
        desired: bool,
        observed: Status,
    ) -> Status {
        let result = change_status(desired, observed);
        match result {
            Status::Ready { .. } => {
                self.fault = None;
                self.synthetic_status = Some((scope, result));
                self.bump();
            }
            Status::Applying => {
                self.synthetic_status = Some((scope, Status::Applying));
            }
            reason => self.fail(reason),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope(owner: u64, epoch: u64, app: AppId, visit: u64) -> Scope {
        Scope { owner, epoch, app, visit: Id::new(visit) }
    }

    fn license(scope: Scope, turn: u64, apps: Option<&[AppId]>) -> client::Event {
        client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: scope.owner, epoch: scope.epoch, turn,
            apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
        })
    }

    // The catalog actor opens the turn before it publishes its personal app set.
    // A loaded library, or an unsolicited completion alone, is not ownership.
    fn publish_license(state: &mut State, scope: Scope, ids: &[AppId]) {
        state.apply(&license(scope, 1, None));
        assert!(!scope.current(state));
        state.apply(&license(scope, 1, Some(ids)));
        assert!(scope.current(state));
    }

    #[test]
    fn m34f_cancelled_privacy_scroll_rejects_old_scope_frame_and_readback() {
        use client::{Event, Link};
        let live = scope(7, 9, 42, 1);
        let opener = Id::new("m34f-opener");
        let layout = Id::new("m34f-layout");
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "owner_a".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
        ]));
        publish_license(&mut state, live, &[42]);
        let status = Status::Ready { private: false, dlc: 0, mixed: false };
        let opened = |state: &State, pos, target| {
            let mut panel = Panel::default();
            panel.enter(Some(live), 10);
            panel.inject_test_status(live, status);
            assert!(panel.begin_review(live, state, 10, opener, true));
            panel.remember_review_parent(live, status, 10, layout, pos, target);
            panel.enter(Some(live), 11);
            panel
        };
        let cancelled = |state: &State, pos, target| {
            let mut panel = opened(state, pos, target);
            assert_eq!(panel.cancel_review(), Some(opener));
            assert!(!panel.reviewing());
            assert!(panel.take_test_confirm_writes().is_empty());
            panel
        };

        // Original owner/epoch/app/visit with no review scrolling also restores
        // both independent values once; it does not synthesize another gesture.
        let mut valid = cancelled(&state, 36.0, 51.0);
        let ret = valid.take_cancelled_parent_scroll(Some(live), &state, 12).unwrap();
        assert_eq!((ret.opener, ret.layout, ret.pos, ret.target), (opener, layout, 36.0, 51.0));
        assert!(valid.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
        assert!(valid.cancel_review().is_none());

        for (current, frame) in [
            (None, 12), // cover, leaf/window loss or a different tab
            (Some(scope(8, 9, 42, 1)), 12),
            (Some(scope(7, 10, 42, 1)), 12),
            (Some(scope(7, 9, 43, 1)), 12),
            (Some(scope(7, 9, 42, 2)), 12),
            (Some(live), 11),
            (Some(live), 13),
        ] {
            let mut panel = cancelled(&state, 36.0, 51.0);
            assert!(panel.take_cancelled_parent_scroll(current, &state, frame).is_none());
            assert!(panel.take_cancelled_parent_scroll(Some(live), &state, 12).is_none(),
                "a rejected receipt must not survive for later replay");
        }
        for status in [Status::Loading, Status::Applying, Status::Unconfirmed] {
            let mut panel = cancelled(&state, 36.0, 51.0);
            panel.inject_test_status(live, status);
            assert!(panel.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
            assert!(panel.take_test_confirm_writes().is_empty());
        }
        for (pos, target) in [(f32::NAN, 0.0), (0.0, f32::INFINITY), (0.0, -1.0)] {
            assert!(cancelled(&state, pos, target)
                .take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
        }
        let mut retired = cancelled(&state, 36.0, 51.0);
        retired.enter(None, 12);
        assert!(retired.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());

        // A fresh catalog turn withdraws the old proof even within the same
        // visit. Neither a late completion nor recovery can replay Cancel.
        let mut superseded = cancelled(&state, 36.0, 51.0);
        state.apply(&license(live, 2, None));
        state.apply(&license(live, 1, Some(&[42])));
        assert!(!live.current(&state));
        assert!(superseded.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
        state.apply(&license(live, 2, Some(&[42])));
        assert!(live.current(&state));
        assert!(superseded.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
        assert!(superseded.take_test_confirm_writes().is_empty());

        let mut offline = cancelled(&state, 36.0, 51.0);
        let mut switched = cancelled(&state, 36.0, 51.0);
        state.apply(&Event::Link(Link::Offline));
        assert!(offline.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
        state.apply(&Event::LoggedIn { steam_id: 8, account: "owner_b".into() });
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 10 });
        state.apply(&Event::Link(Link::Online));
        assert!(switched.take_cancelled_parent_scroll(Some(live), &state, 12).is_none());
    }

    #[test]
    fn w52_account_privacy_review_blocks_same_frame_old_owner_app_visit_and_generation() {
        let live = scope(7, 9, 42, 1);
        let r = ReviewGate { scope: live, shown_at: 10, revision: 3, desired: true };
        assert!(!r.admits(Some(live), 10, 3));
        assert!(r.admits(Some(live), 11, 3));
        for wrong in [scope(8, 9, 42, 1), scope(7, 10, 42, 1),
            scope(7, 9, 43, 1), scope(7, 9, 42, 2)] {
            assert!(!r.admits(Some(wrong), 11, 3));
        }
        assert!(!r.admits(None, 11, 3));
        assert!(!r.admits(Some(live), 11, 4));
    }

    #[test]
    fn w52_account_privacy_panel_never_adopts_an_old_read_or_error_on_reentry() {
        let live = scope(7, 9, 42, 1);
        let mut panel = Panel::default();
        panel.enter(Some(live), 1);
        panel.fail(Status::Unconfirmed);
        let rev = panel.revision();
        panel.enter(Some(live), 2);
        assert_eq!(panel.fault, Some(Status::Unconfirmed));
        assert_eq!(panel.revision(), rev);
        panel.enter(Some(scope(7, 10, 42, 1)), 3);
        assert!(panel.fault.is_none());
        assert!(panel.watch.is_none() && panel.pending.is_none() && panel.review.is_none());
        panel.fail(Status::Failed);
        panel.enter(Some(scope(7, 10, 42, 1)), 5);
        assert!(panel.fault.is_none()); // missing painted visit invalidates readback
        panel.enter(None, 6);
        assert!(panel.scope.is_none());
        assert!(panel.cancel_review().is_none());
    }

    #[test]
    fn w52_account_privacy_scope_matches_current_personal_license_not_library_membership() {
        use client::{CurrentCatalogLicense, Event, Link};
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
            model::OwnedApp { app_id: 43, kind: "game".into(), ..Default::default() },
        ]));
        let receipt = |owner, epoch, turn, apps: Option<&[AppId]>|
            Event::CurrentCatalogLicense(CurrentCatalogLicense { owner, epoch, turn,
                apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())) });
        let current = scope(7, 9, 42, 1);
        assert!(!current.current(&state));
        state.apply(&receipt(7, 9, 1, None));
        state.apply(&receipt(8, 9, 1, Some(&[42])));
        assert!(!current.current(&state));
        state.apply(&receipt(7, 9, 1, Some(&[42])));
        assert!(current.current(&state));
        assert!(!scope(7, 9, 43, 1).current(&state)); // catalog row alone is not personal ownership
        state.apply(&receipt(7, 9, 2, None));
        assert!(!current.current(&state));
        state.apply(&receipt(7, 9, 1, Some(&[42])));
        assert!(!current.current(&state));
        state.apply(&receipt(7, 9, 2, Some(&[42])));
        assert!(current.current(&state));
        state.apply(&Event::Link(Link::Offline));
        assert!(!current.current(&state));
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        assert!(!current.current(&state));
    }

    #[test]
    fn m25n_failed_review_focus_return_is_one_shot_for_the_original_visit() {
        let live = scope(7, 9, 42, 1);
        let mut panel = Panel::default();
        panel.enter(Some(live), 1);
        panel.review_return = Some(live);
        assert!(panel.take_review_return(Some(live)));
        assert!(!panel.take_review_return(Some(live)));
        for changed in [None, Some(scope(8, 9, 42, 1)), Some(scope(7, 10, 42, 1)),
            Some(scope(7, 9, 43, 1)), Some(scope(7, 9, 42, 2))] {
            panel.review_return = Some(live);
            assert!(!panel.take_review_return(changed));
            assert!(!panel.take_review_return(Some(live)));
        }
        panel.review_return = Some(live);
        panel.enter(Some(live), 3); // missed paint retires old review/focus
        assert!(!panel.take_review_return(Some(live)));
    }

    #[test]
    fn m24l_private_game_confirmation_requires_matching_published_readback() {
        use client::{Event, Link};
        let public = Status::Ready { private: false, dlc: 2, mixed: false };
        let private = Status::Ready { private: true, dlc: 2, mixed: false };
        let mixed_private = Status::Ready { private: true, dlc: 2, mixed: true };
        let mixed_public = Status::Ready { private: false, dlc: 2, mixed: true };
        assert_eq!(change_status(true, Status::Applying), Status::Applying);
        assert_eq!(change_status(true, public), Status::Mismatch);
        assert_eq!(change_status(true, mixed_private), Status::Mismatch);
        assert_eq!(change_status(true, private), private);
        assert_eq!(change_status(false, public), public);
        assert_eq!(change_status(false, mixed_public), Status::Mismatch);
        assert_eq!(change_status(false, Status::Unavailable), Status::Unavailable);
        assert_eq!(public.label_for_lang(i18n::Lang::English), "Not marked as private");
        assert_eq!(private.label_for_lang(i18n::Lang::SimplifiedChinese), "私密");
        assert_eq!(public.label_for_lang(i18n::Lang::SimplifiedChinese), "未标记为私密");

        // Exact mixed readback admits both directions (align to current game mark OR invert),
        // while non-mixed same-value never admits a review or queues a write.
        assert_eq!(review_mode_for_status(mixed_private, true), Some(ReviewMode::AlignDlcToGame));
        assert_eq!(review_mode_for_status(mixed_private, false), Some(ReviewMode::Invert));
        assert_eq!(review_mode_for_status(mixed_public, false), Some(ReviewMode::AlignDlcToGame));
        assert_eq!(review_mode_for_status(mixed_public, true), Some(ReviewMode::Invert));
        assert_eq!(review_mode_for_status(private, true), None);
        assert_eq!(review_mode_for_status(public, false), None);
        assert_eq!(review_mode_for_status(Status::Ready { private: true, dlc: 0, mixed: true }, true), None);
        for non_ready in [Status::Unread, Status::Loading, Status::Applying, Status::TimedOut, Status::Rejected, Status::Mismatch] {
            assert_eq!(review_mode_for_status(non_ready, true), None);
            assert_eq!(review_mode_for_status(non_ready, false), None);
        }

        // Full Panel lifecycle: bidirectional mixed convergence, non-mixed rejection,
        // cancel/back/account-switch zero writes, and failed/still-mixed no false success.
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "owner_a".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
            model::OwnedApp { app_id: 100, kind: "dlc".into(), parent: Some(42), ..Default::default() },
            model::OwnedApp { app_id: 101, kind: "dlc".into(), parent: Some(42), ..Default::default() },
        ]));
        let live = scope(7, 9, 42, 1);
        let mut unsolicited = Panel::default();
        unsolicited.enter(Some(live), 1);
        unsolicited.inject_test_status(live, mixed_private);
        state.apply(&license(live, 1, Some(&[42, 100, 101])));
        assert!(!live.current(&state));
        assert!(!unsolicited.begin_review(live, &state, 1, Id::new("unsolicited"), true));
        assert!(!unsolicited.reviewing());
        assert!(unsolicited.take_test_confirm_writes().is_empty());
        publish_license(&mut state, live, &[42, 100, 101]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let align_opener = Id::unique("fixture-align");
        let invert_opener = Id::unique("fixture-invert");

        // 1. Non-mixed same-value never opens review or queues a write.
        let mut panel = Panel::default();
        panel.enter(Some(live), 1);
        panel.inject_test_status(live, private);
        assert!(!panel.begin_review(live, &state, 1, align_opener, true));
        assert!(!panel.reviewing());
        assert!(panel.take_test_confirm_writes().is_empty());
        panel.inject_test_status(live, public);
        assert!(!panel.begin_review(live, &state, 1, align_opener, false));
        assert!(!panel.reviewing());
        assert!(panel.take_test_confirm_writes().is_empty());

        // 2. Mixed game=Private / DLC=Public: align to Private, cancel/back zero writes,
        //    same-frame confirm rejected, later-frame confirm succeeds only after converged readback.
        panel.enter(Some(live), 2);
        panel.inject_test_status(live, mixed_private);
        assert!(panel.begin_review(live, &state, 2, align_opener, true));
        assert_eq!(panel.review_details(), Some((true, 2, align_opener, ReviewMode::AlignDlcToGame)));
        // Cancel restores opener and writes nothing.
        assert_eq!(panel.cancel_review(), Some(align_opener));
        assert!(!panel.reviewing());
        assert!(panel.take_test_confirm_writes().is_empty());

        // Reopen, same-frame confirm is blocked (no write, review retired as Expired).
        assert!(panel.begin_review(live, &state, 2, align_opener, true));
        let rev_same = panel.revision();
        assert!(!panel.confirm(Some(live), &state, &client, 2, rev_same));
        assert!(panel.take_test_confirm_writes().is_empty());
        assert_eq!(panel.status(&state), Status::Expired);

        // Reopen on next frame, confirm on later frame, verify still-mixed fails with Mismatch (no false success).
        panel.enter(Some(live), 3);
        panel.inject_test_status(live, mixed_private);
        assert!(panel.begin_review(live, &state, 3, align_opener, true));
        let rev = panel.revision();
        panel.enter(Some(live), 4);
        assert!(panel.confirm(Some(live), &state, &client, 4, rev));
        assert_eq!(panel.take_test_confirm_writes(), vec![(live, true, ReviewMode::AlignDlcToGame)]);
        assert_eq!(panel.apply_test_readback_outcome(live, true, mixed_private), Status::Mismatch);
        assert_eq!(panel.status(&state), Status::Mismatch);
        assert_eq!(panel.apply_test_readback_outcome(live, true, Status::TimedOut), Status::TimedOut);
        assert_eq!(panel.status(&state), Status::TimedOut);
        assert_eq!(panel.apply_test_readback_outcome(live, true, private), private);
        assert_eq!(panel.status(&state), private);

        // 3. Mixed game=Public / DLC=Private: align to Public (desired=false) works cleanly.
        panel.enter(Some(live), 5);
        panel.inject_test_status(live, mixed_public);
        assert!(panel.begin_review(live, &state, 5, align_opener, false));
        assert_eq!(panel.review_details(), Some((false, 2, align_opener, ReviewMode::AlignDlcToGame)));
        let rev = panel.revision();
        panel.enter(Some(live), 6);
        assert!(panel.confirm(Some(live), &state, &client, 6, rev));
        assert_eq!(panel.take_test_confirm_writes(), vec![(live, false, ReviewMode::AlignDlcToGame)]);
        assert_eq!(panel.apply_test_readback_outcome(live, false, mixed_public), Status::Mismatch);
        assert_eq!(panel.apply_test_readback_outcome(live, false, public), public);
        assert_eq!(panel.status(&state), public);

        // 4. Reverse action on mixed remains distinct (`ReviewMode::Invert`), and account switch/retire writes nothing.
        panel.enter(Some(live), 7);
        panel.inject_test_status(live, mixed_private);
        assert!(panel.begin_review(live, &state, 7, invert_opener, false));
        assert_eq!(panel.review_details(), Some((false, 2, invert_opener, ReviewMode::Invert)));
        let rev_before_switch = panel.revision();
        state.apply(&Event::LoggedIn { steam_id: 8, account: "owner_b".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 10 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
        ]));
        publish_license(&mut state, scope(8, 10, 42, 2), &[42]);
        assert!(!panel.confirm(Some(live), &state, &client, 8, rev_before_switch));
        assert!(panel.take_test_confirm_writes().is_empty());
        assert_eq!(panel.status(&state), Status::Unavailable);
    }


    #[test]
    fn m43q_privacy_review_retires_before_paint_when_exact_summary_changes() {
        use client::{Event, Link};

        let live = scope(7, 9, 42, 1);
        let opener = Id::new("m43q-privacy-review-opener");
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "synthetic".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
            model::OwnedApp { app_id: 100, kind: "dlc".into(), parent: Some(42), ..Default::default() },
            model::OwnedApp { app_id: 101, kind: "dlc".into(), parent: Some(42), ..Default::default() },
        ]));
        publish_license(&mut state, live, &[42, 100, 101]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let shown = Status::Ready { private: true, dlc: 2, mixed: true };
        // The painter calls status before reading/rendering review_details.
        // In particular, the restricted-DLC row can still offer Invert for
        // desired=false; comparing only the mode would keep the old count.
        for next in [
            Status::Ready { private: true, dlc: 1, mixed: true },
            Status::Ready { private: true, dlc: 2, mixed: false },
            Status::Ready { private: false, dlc: 2, mixed: true },
            Status::MissingProof,
        ] {
            let mut panel = Panel::default();
            panel.enter(Some(live), 10);
            panel.inject_test_status(live, shown);
            assert!(panel.begin_review(live, &state, 10, opener, false));
            assert_eq!(panel.review_details(), Some((false, 2, opener, ReviewMode::Invert)));
            let prior_revision = panel.revision();
            panel.enter(Some(live), 11);
            assert_eq!(panel.status(&state), shown);
            assert!(panel.reviewing(), "unchanged current proof keeps the review cancellable");
            panel.inject_test_status(live, next);
            assert_eq!(panel.status(&state), Status::Expired, "new readback={next:?}");
            assert!(panel.review_details().is_none(), "never paint the prior more-public offer");
            assert!(panel.take_review_return(Some(live)));
            assert!(!panel.take_review_return(Some(live)));
            assert!(panel.cancel_review().is_none());
            assert!(!panel.confirm(Some(live), &state, &client, 11, prior_revision));
            assert!(panel.take_test_confirm_writes().is_empty());
            assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));

            // A new current, independent preview can open and cancel without a write.
            let fresh = Status::Ready { private: false, dlc: 1, mixed: false };
            panel.enter(Some(live), 12);
            panel.inject_test_status(live, fresh);
            assert!(panel.begin_review(live, &state, 12, opener, true));
            assert_eq!(panel.review_details(), Some((true, 1, opener, ReviewMode::Invert)));
            assert_eq!(panel.cancel_review(), Some(opener));
            assert!(panel.take_test_confirm_writes().is_empty());
        }
    }

    #[test]
    fn m24l_private_game_toggle_timeout_and_rejection_remain_unverified() {
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
        let change = |cause| error_status(PrivateAppActorError::Change(cause));
        assert_eq!(change(C::ToggleUnconfirmed(R::Rejected(2))), Status::Rejected);
        assert_eq!(change(C::ToggleUnconfirmed(R::Timeout)), Status::Unconfirmed);
        assert_eq!(change(C::ReadbackUnconfirmed(R::Timeout)), Status::Unconfirmed);
        assert_eq!(change(C::ReadbackUnconfirmed(R::Rejected(2))), Status::Unconfirmed);
    }

    #[test]
    fn w53_private_game_discloses_unconfirmed_write_after_timeout() {
        use client::{Event, Link};
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};

        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![model::OwnedApp {
            app_id: 42, kind: "game".into(), ..Default::default()
        }]));
        let live = scope(7, 9, 42, 1);
        publish_license(&mut state, live, &[42]);
        assert!(live.current(&state));

        assert_eq!(error_status(PrivateAppActorError::Read(R::Timeout)), Status::TimedOut);
        assert_eq!(error_status(PrivateAppActorError::Change(C::NotIssued(R::Timeout))), Status::TimedOut);
        assert_eq!(error_status(PrivateAppActorError::Change(C::ToggleUnconfirmed(R::Rejected(2)))), Status::Rejected);
        assert_eq!(Status::Unconfirmed.label_for_lang(i18n::Lang::English),
            "Steam game privacy change unconfirmed. Refresh to check.");
        assert_eq!(Status::Unconfirmed.label_for_lang(i18n::Lang::SimplifiedChinese),
            "\u{5c1a}\u{672a}\u{786e}\u{8ba4} Steam \u{6e38}\u{620f}\u{9690}\u{79c1}\u{7684}\u{66f4}\u{6539}\u{ff0c}\u{8bf7}\u{5237}\u{65b0}\u{786e}\u{8ba4}\u{3002}");

        // Exercise the production oneshot consumer, not only the label helper.
        // A prior verified-looking public or private bool must be discarded.
        for desired in [false, true] {
            for cause in [C::ToggleUnconfirmed(R::Timeout), C::ReadbackUnconfirmed(R::Timeout)] {
                let mut panel = Panel::default();
                panel.enter(Some(live), 1);
                panel.inject_test_status(live, Status::Ready {
                    private: !desired, dlc: 0, mixed: false,
                });
                let (send, receive) = tokio::sync::oneshot::channel();
                panel.pending = Some(PendingChange { desired, dlc: None, reply: Some(receive) });
                assert_eq!(panel.status(&state), Status::Applying);
                assert!(send.send(Err(PrivateAppActorError::Change(cause))).is_ok());
                assert_eq!(panel.status(&state), Status::Unconfirmed);
                assert!(!panel.waiting());
                assert!(panel.pending.is_none() && panel.watch.is_none());
                assert!(panel.synthetic_status.is_none());
                assert!(!panel.begin_review(live, &state, 2, Id::new("repeat"), desired));
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let client = Client::from_sender(tx);
                let revision = panel.revision();
                assert!(!panel.confirm(Some(live), &state, &client, 2, revision));
                assert!(panel.take_test_confirm_writes().is_empty());
                assert!(rx.try_recv().is_err());
                assert_eq!(panel.status(&state), Status::Unconfirmed);

                // A new visit cannot inherit the uncertain result or the old proof.
                panel.enter(Some(scope(7, 9, 42, 2)), 2);
                assert_eq!(panel.status(&state), Status::Unread);
                assert!(!panel.reviewing());
            }
        }
    }

    #[test]
    fn m54o_pending_revocation_after_submit_is_unconfirmed_and_requires_fresh_review() {
        use client::{Event, Link};
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![model::OwnedApp {
            app_id: 42, kind: "game".into(), ..Default::default()
        }]));
        let live = scope(7,9,42,1);
        publish_license(&mut state,live,&[42]);
        let opener = Id::unique("m54o-private-review");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        for desired in [false,true] {
            for revoked in [PrivateAppActorError::StaleSnapshot, PrivateAppActorError::NotCurrent] {
                let mut panel = Panel::default();
                panel.enter(Some(live),10);
                panel.inject_test_status(live,Status::Ready { private: !desired, dlc: 0, mixed: false });
                assert!(panel.begin_review(live,&state,10,opener,desired));
                let rev = panel.revision();
                panel.enter(Some(live),11);
                assert!(panel.confirm(Some(live),&state,&client,11,rev));
                assert_eq!(panel.take_test_confirm_writes(),vec![(live,desired,ReviewMode::Invert)]);
                // Actual production reply consumer. The actor uses StaleSnapshot
                // both before sending and when a hint invalidates a fresh Get
                // after Toggle was already issued. It cannot prove no change.
                let (send,receive) = tokio::sync::oneshot::channel();
                panel.pending = Some(PendingChange { desired,dlc:None,reply:Some(receive) });
                assert_eq!(panel.status(&state),Status::Applying);
                assert!(panel.waiting());
                assert!(send.send(Err(revoked)).is_ok());
                assert_eq!(panel.status(&state),Status::Unconfirmed,
                    "ambiguous pending invalidation must not be ordinary stale selection");
                assert!(!panel.waiting() && panel.presentation.is_none() && panel.watch.is_none());
                assert!(panel.pending.is_none() && panel.synthetic_status.is_none());
                assert!(!panel.begin_review(live,&state,11,opener,!desired));
                assert!(!panel.confirm(Some(live),&state,&client,11,rev));
                assert!(panel.take_test_confirm_writes().is_empty());
                assert!(rx.try_recv().is_err());
                assert_eq!(panel.status(&state),Status::Unconfirmed);

                // A newly published synthetic current Get can establish either
                // value; it does not retry. Reverse requires a later new review.
                panel.inject_test_status(live,Status::Ready { private: desired,dlc:0,mixed:false });
                assert_eq!(panel.status(&state),Status::Ready { private:desired,dlc:0,mixed:false });
                assert!(!panel.begin_review(live,&state,11,opener,desired));
                assert!(panel.begin_review(live,&state,11,opener,!desired));
                let fresh = panel.revision();
                panel.enter(Some(live),12);
                assert!(panel.confirm(Some(live),&state,&client,12,fresh));
                assert_eq!(panel.take_test_confirm_writes(),vec![(live,!desired,ReviewMode::Invert)]);
                panel.inject_test_pending_error(!desired,PrivateAppActorError::Change(
                    C::ToggleUnconfirmed(R::Rejected(2))));
                assert_eq!(panel.status(&state),Status::Rejected);
                assert!(!panel.waiting() && !panel.begin_review(live,&state,12,opener,!desired));
                assert!(panel.take_test_confirm_writes().is_empty());
                assert!(rx.try_recv().is_err());
            }
        }

        let mut switched = Panel::default();
        switched.enter(Some(live),20);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        switched.pending = Some(PendingChange { desired:true,dlc:None,reply:Some(receiver) });
        assert_eq!(switched.status(&state),Status::Applying);
        state.apply(&Event::LoggedIn { steam_id:8, account:"fixture-new".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner:8, epoch:10 });
        state.apply(&Event::Apps(vec![model::OwnedApp { app_id:42, kind:"game".into(), ..Default::default() }]));
        let successor = scope(8,10,42,2);
        publish_license(&mut state,successor,&[42]);
        switched.enter(Some(successor),21);
        assert!(sender.send(Err(PrivateAppActorError::StaleSnapshot)).is_err());
        assert_eq!(switched.status(&state),Status::Unread);
        assert!(!switched.take_review_return(Some(successor)));
        assert!(switched.take_test_confirm_writes().is_empty());
    }

    #[test]
    fn m54o_pending_known_rejection_and_not_issued_are_not_ambiguous_success() {
        use client::{Event, Link};
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
        use PrivateAppActorError as E;
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![model::OwnedApp {
            app_id: 42, kind: "game".into(), ..Default::default()
        }]));
        let live = scope(7,9,42,1);
        publish_license(&mut state,live,&[42]);
        let ready = Status::Ready { private: false,dlc:0,mixed:false };
        let cases = [
            (E::Busy,Status::Busy),
            (E::Change(C::NotIssued(R::WrongOwner)),Status::Expired),
            (E::Change(C::NotIssued(R::Offline)),Status::Unavailable),
            (E::Change(C::NotIssued(R::Timeout)),Status::TimedOut),
            (E::Change(C::NotIssued(R::Rejected(2))),Status::Rejected),
            (E::Change(C::ToggleUnconfirmed(R::Rejected(2))),Status::Rejected),
            (E::Change(C::ReadbackUnconfirmed(R::Rejected(2))),Status::Unconfirmed),
            (E::Change(C::ReadbackMismatch),Status::Mismatch),
        ];
        for (error, expected) in cases {
            let mut panel = Panel::default();
            panel.enter(Some(live),10);
            panel.inject_test_status(live,ready);
            panel.inject_test_pending_error(true,error);
            assert_eq!(panel.status(&state),expected,"specific actor error {error:?}");
            assert_eq!(panel.status(&state),expected);
            assert!(panel.pending.is_none() && panel.presentation.is_none() && panel.synthetic_status.is_none());
            assert!(!panel.waiting());
            assert!(!panel.begin_review(live,&state,10,Id::unique("m54o-no-retry"),true));
        }
        // Consumed success receipt alone, without a published watch proof,
        // and a transport with no terminal result both remain unconfirmed.
        let mut panel = Panel::default();
        panel.enter(Some(live),10);
        panel.inject_test_status(live,ready);
        panel.pending = Some(PendingChange { desired:true,dlc:None,reply:None });
        assert_eq!(panel.status(&state),Status::Unconfirmed);
        panel.inject_test_status(live,ready);
        let (send,receive) = tokio::sync::oneshot::channel();
        panel.pending = Some(PendingChange { desired:true,dlc:None,reply:Some(receive) });
        drop(send);
        assert_eq!(panel.status(&state),Status::Unconfirmed);
        assert!(panel.pending.is_none() && panel.synthetic_status.is_none());
        assert!(!panel.waiting());
    }


    #[test]
    fn m51d_timeout_reopen_cannot_adopt_an_old_visibility_control() {
        use client::{Event, Link};
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![model::OwnedApp {
            app_id: 42, kind: "game".into(), ..Default::default()
        }]));
        let old = scope(7, 9, 42, 1);
        let live = scope(7, 9, 42, 2);
        publish_license(&mut state, old, &[42]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let opener = Id::unique("m51d-privacy-fixture");
        let ready = Status::Ready { private: true, dlc: 1, mixed: true };
        let mut panel = Panel::default();
        panel.enter(Some(old), 10);
        panel.inject_test_status(old, ready);
        panel.inject_test_pending_error(false, PrivateAppActorError::Change(
            C::ReadbackUnconfirmed(R::Timeout),
        ));
        assert_eq!(panel.status(&state), Status::Unconfirmed);
        assert!(!panel.begin_review(old, &state, 10, opener, false));

        panel.enter(Some(live), 11);
        assert_eq!(panel.status(&state), Status::Unread);
        panel.inject_test_status(live, ready);
        // A fresh observation in the new visit does not renew an old painted
        // control, even if the app and requested visibility are identical.
        assert!(!panel.begin_review(live, &state, 10, opener, true));
        assert!(!panel.reviewing());
        assert!(panel.begin_review(live, &state, 11, opener, true));
        assert_eq!(panel.review_details().map(|r| r.3), Some(ReviewMode::AlignDlcToGame));
        assert_eq!(panel.cancel_review(), Some(opener));
        assert!(panel.begin_review(live, &state, 11, opener, false));
        assert_eq!(panel.review_details().map(|r| r.3), Some(ReviewMode::Invert));
        let rev = panel.revision();
        state.apply(&Event::Link(Link::Offline));
        panel.enter(None, 12);
        assert_eq!(panel.status(&state), Status::Unavailable);
        assert!(!panel.confirm(Some(live), &state, &client, 12, rev));
        assert!(panel.take_test_confirm_writes().is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w52_account_privacy_error_never_projects_as_public() {
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};
        for error in [PrivateAppActorError::NotCurrent, PrivateAppActorError::Busy,
            PrivateAppActorError::StaleSnapshot, PrivateAppActorError::Read(R::Timeout),
            PrivateAppActorError::Read(R::Offline),
            PrivateAppActorError::Change(C::ReadbackMismatch),
            PrivateAppActorError::Change(C::ReadbackUnconfirmed(R::Transport))] {
            assert!(!matches!(error_status(error), Status::Ready { .. }));
        }
    }

    #[test]
    fn m28z_account_privacy_offline_recovery_and_account_switch_retire_stale_state() {
        use client::{CurrentCatalogLicense, Event, Link};
        use client::profile_edit::private_apps::{PrivateAppChangeError as C, PrivateAppError as R};

        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "owner_a".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
            model::OwnedApp { app_id: 100, kind: "dlc".into(), parent: Some(42), ..Default::default() },
            model::OwnedApp { app_id: 101, kind: "tool".into(), ..Default::default() },
        ]));
        let receipt = |owner, epoch, turn, apps: Option<&[AppId]>| Event::CurrentCatalogLicense(
            CurrentCatalogLicense {
                owner, epoch, turn,
                apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
            },
        );
        state.apply(&receipt(7, 9, 1, None));
        state.apply(&receipt(7, 9, 1, Some(&[42, 100, 101])));

        let live_a = scope(7, 9, 42, 1);
        assert!(live_a.current(&state));
        assert!(!scope(7, 9, 100, 1).current(&state)); // DLC row is not a top-level game
        assert!(!scope(7, 9, 101, 1).current(&state)); // tool row is not a game

        // Network failure -> offline retires panel -> online re-entry starts clean at Unread.
        let mut panel = Panel::default();
        panel.enter(Some(live_a), 10);
        panel.fail(Status::TimedOut);
        assert_eq!(panel.status(&state), Status::TimedOut);
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(panel.status(&state), Status::Unavailable);
        assert!(panel.scope.is_none() && panel.fault.is_none() && panel.review_return.is_none());
        state.apply(&Event::Link(Link::Online));
        state.apply(&receipt(7, 9, 1, Some(&[42, 100, 101])));
        assert!(!live_a.current(&state));

        // Reconnect admits a new login epoch and a fresh catalogue turn.
        state.apply(&Event::LoggedIn { steam_id: 7, account: "owner_a".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        let recovered_a = scope(7, 10, 42, 1);
        state.apply(&receipt(7, 10, 1, None));
        state.apply(&receipt(7, 9, 1, Some(&[42, 100, 101])));
        assert!(!recovered_a.current(&state));
        state.apply(&receipt(7, 10, 1, Some(&[42, 100, 101])));
        assert!(!live_a.current(&state));
        panel.enter(Some(recovered_a), 11);
        assert_eq!(panel.status(&state), Status::Unread);

        // Tab/page exit retires stale fault and review_return, bumping revision.
        panel.fail(Status::Interrupted);
        panel.review_return = Some(recovered_a);
        let rev_before_exit = panel.revision();
        panel.enter(None, 12);
        assert_ne!(panel.revision(), rev_before_exit);
        assert!(panel.fault.is_none() && panel.review_return.is_none());

        // Account switch retires previous owner's fault and review return.
        panel.enter(Some(recovered_a), 13);
        panel.fail(Status::Unconfirmed);
        panel.review_return = Some(recovered_a);
        let rev_before_switch = panel.revision();
        state.apply(&Event::LoggedIn { steam_id: 8, account: "owner_b".into() });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 11 });
        state.apply(&Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() },
        ]));
        let live_b = scope(8, 11, 42, 1);
        state.apply(&receipt(8, 11, 1, None));
        state.apply(&receipt(7, 11, 1, Some(&[42])));
        assert!(!live_b.current(&state));
        state.apply(&receipt(8, 11, 1, Some(&[42])));
        assert!(!recovered_a.current(&state));
        assert!(live_b.current(&state));
        panel.enter(Some(live_b), 14);
        assert_ne!(panel.revision(), rev_before_switch);
        assert_eq!(panel.status(&state), Status::Unread);
        assert!(!panel.take_review_return(Some(live_b)));

        // Complete network/permission/account-switch error status coverage.
        assert_eq!(error_status(PrivateAppActorError::Read(R::Transport)), Status::Interrupted);
        assert_eq!(error_status(PrivateAppActorError::Read(R::MissingList)), Status::MissingProof);
        assert_eq!(error_status(PrivateAppActorError::Read(R::Malformed)), Status::MissingProof);
        assert_eq!(error_status(PrivateAppActorError::Read(R::WrongOwner)), Status::Expired);
        assert_eq!(error_status(PrivateAppActorError::Read(R::ScopeChanged)), Status::Expired);
        assert_eq!(error_status(PrivateAppActorError::Change(C::NotIssued(R::WrongOwner))), Status::Expired);
        assert_eq!(error_status(PrivateAppActorError::Change(C::NotIssued(R::ScopeChanged))), Status::Expired);
        assert_eq!(error_status(PrivateAppActorError::Change(C::NotIssued(R::Offline))), Status::Unavailable);
        assert_eq!(error_status(PrivateAppActorError::Change(C::ToggleUnconfirmed(R::Transport))), Status::Unconfirmed);
        assert_eq!(error_status(PrivateAppActorError::Change(C::ReadbackUnconfirmed(R::Transport))), Status::Unconfirmed);
    }
}
