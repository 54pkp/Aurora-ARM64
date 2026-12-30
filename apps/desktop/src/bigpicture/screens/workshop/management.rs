//! Evidence and readback for Workshop management. No mutation dispatch lives here.
use super::{DetailVisit, WorkshopMutationTicket, hub, t};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PriorReceipt {
    pub subscription: Option<bool>,
    pub kept_files: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unconfirmed {
    pub request: WorkshopMutationTicket,
    pub prior: PriorReceipt,
}

impl Unconfirmed {
    pub(super) fn is_unsubscribe(self) -> bool {
        !self.request.subscribe
    }

    pub(super) fn notice(self) -> &'static str {
        if self.request.subscribe {
            t!("Subscribe result not confirmed.")
        } else {
            t!("Unsubscribe result not confirmed.")
        }
    }

    pub(super) fn prior_notice(self) -> &'static str {
        match (self.prior.subscription, self.prior.kept_files) {
            (Some(true), _) => t!("Last confirmed: subscribed."),
            (Some(false), true) => t!("Last confirmed: unsubscribed; local files were kept."),
            (Some(false), false) => t!("Last confirmed: unsubscribed."),
            (None, _) => t!("No earlier subscription confirmation."),
        }
    }
}

pub(super) struct MembershipCheck {
    visit: DetailVisit,
    target: hub::MembershipTarget,
    pub original: Unconfirmed,
    pub ticket: hub::MembershipTicket,
    cache_epoch: u64,
    deadline: Instant,
}

impl MembershipCheck {
    pub(super) fn new(visit: DetailVisit, target: hub::MembershipTarget, original: Unconfirmed,
        ticket: hub::MembershipTicket, cache_epoch: u64, now: Instant) -> Self {
        Self { visit, target, original, ticket, cache_epoch, deadline: now + Duration::from_secs(20) }
    }

    pub(super) fn matches(&self, visit: Option<DetailVisit>, target: Option<hub::MembershipTarget>,
        original: Option<Unconfirmed>, cache_epoch: u64) -> bool {
        Some(self.visit) == visit && Some(self.target) == target
            && Some(self.original) == original && self.cache_epoch == cache_epoch
    }

    pub(super) fn remaining(&self, now: Instant) -> Option<Duration> {
        (now < self.deadline).then(|| self.deadline.saturating_duration_since(now))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DependencyEvidence { Ready, Missing, Unknown }

impl DependencyEvidence {
    pub(super) fn classify(missing: bool, complete: bool, unknown: bool) -> Self {
        if missing { Self::Missing }
        else if complete && !unknown { Self::Ready }
        else { Self::Unknown }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ready => t!("Required items ready"),
            Self::Missing => t!("Known missing requirements"),
            Self::Unknown => t!("Required items unverified"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DependencyFilter {
    #[default]
    All,
    Missing,
    Unknown,
}

impl DependencyFilter {
    pub(super) const ALL: [Self; 3] = [Self::All, Self::Missing, Self::Unknown];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => t!("All"),
            Self::Missing => t!("Missing requirements"),
            Self::Unknown => t!("Unverified"),
        }
    }
    pub(super) fn matches(self, evidence: DependencyEvidence) -> bool {
        match self {
            Self::All => true,
            Self::Missing => evidence == DependencyEvidence::Missing,
            Self::Unknown => evidence == DependencyEvidence::Unknown,
        }
    }
}
