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

#[cfg(test)]
mod m53z_return_regression {
    use super::*;
    use super::super::{BigPicture, Command, DetailRead, DetailReadState, Event, History, Page,
        UnsubscribeChoice, UnsubscribeDecision, UnsubscribeTarget, begin_unsubscribe,
        finish_unsubscribe, review_target, subscription_action_display, subscription_row};

    fn visit(item:u64, page_epoch:u64) -> DetailVisit {
        DetailVisit { owner:41, launch_epoch:3, app:11, item, language:"english",
            page_epoch, parent:None }
    }

    fn target(v:DetailVisit) -> hub::MembershipTarget {
        hub::MembershipTarget { owner:v.owner, app:v.app, creator:88, file:v.item,
            kind:hub::FileKind::Items }
    }

    #[test]
    fn membership_check_reentry_parent_prior_and_deadline_are_exact() {
        let v=visit(7,21);
        let t=target(v);
        let cache=hub::Cache::default();
        let original=Unconfirmed {
            request:WorkshopMutationTicket::new(v.owner,v.app,v.item,false).unwrap(),
            prior:PriorReceipt { subscription:Some(true),kept_files:false },
        };
        let tick=cache.membership_ticket(t,hub::MembershipList::Subscriptions).unwrap();
        let now=Instant::now();
        let check=MembershipCheck::new(v,t,original,tick,cache.membership_epoch(),now);
        assert_eq!(check.ticket,tick);
        assert!(check.matches(Some(v),Some(t),Some(original),cache.membership_epoch()));
        for changed in [
            DetailVisit { owner:42,..v }, DetailVisit { launch_epoch:4,..v },
            DetailVisit { app:12,..v }, DetailVisit { item:8,..v },
            DetailVisit { language:"schinese",..v }, DetailVisit { page_epoch:22,..v },
            DetailVisit { parent:Some(99),..v },
        ] {
            assert!(!check.matches(Some(changed),Some(t),Some(original),cache.membership_epoch()));
        }
        for changed in [
            hub::MembershipTarget { owner:42,..t },hub::MembershipTarget { app:12,..t },
            hub::MembershipTarget { creator:89,..t },hub::MembershipTarget { file:8,..t },
            hub::MembershipTarget { kind:hub::FileKind::Collections,..t },
        ] {
            assert!(!check.matches(Some(v),Some(changed),Some(original),cache.membership_epoch()));
        }
        for changed in [
            Unconfirmed { request:WorkshopMutationTicket::new(v.owner,v.app,v.item,false).unwrap(),..original },
            Unconfirmed { request:WorkshopMutationTicket::new(v.owner,v.app,v.item,true).unwrap(),..original },
            Unconfirmed { prior:PriorReceipt {subscription:Some(false),kept_files:true},..original },
        ] {
            assert!(!check.matches(Some(v),Some(t),Some(changed),cache.membership_epoch()));
        }
        assert!(!check.matches(None,Some(t),Some(original),cache.membership_epoch()));
        assert!(!check.matches(Some(v),None,Some(original),cache.membership_epoch()));
        assert!(!check.matches(Some(v),Some(t),None,cache.membership_epoch()));
        assert!(!check.matches(Some(v),Some(t),Some(original),hub::Cache::default().membership_epoch()));
        assert_eq!(check.remaining(now),Some(Duration::from_secs(20)));
        assert_eq!(check.remaining(now+Duration::from_millis(19_999)),Some(Duration::from_millis(1)));
        assert_eq!(check.remaining(now+Duration::from_secs(20)),None);
        assert_eq!(check.remaining(now+Duration::from_secs(21)),None);
    }

    // All rows/read witnesses are fixture-only. Admission, reply settlement,
    // navigation helpers, membership poll and button projection are production.
    fn ready(h:&mut History,v:DetailVisit,now:Instant) {
        h.detail_read=Some(DetailRead {
            visit:v,
            ticket:hub::WorkshopItemTicket {
                owner:v.owner,launch_epoch:v.launch_epoch,app_id:v.app,file_id:v.item,
                language:v.language.into(),attempt:h.allocate_req(),
            },
            deadline:now+Duration::from_secs(10),state:DetailReadState::Ready,
        });
    }

    fn unknown(h:&mut History,v:DetailVisit,subscribe:bool) -> Unconfirmed {
        let target=UnsubscribeTarget {owner:v.owner,app:v.app,item:v.item};
        let cmd=if subscribe {Command::WorkshopSubscribe {app_id:v.app,file_id:v.item}}
            else {Command::UnsubscribeWorkshop {app_id:v.app,file_id:v.item}};
        let Some(Command::WorkshopMutation(ticket))=h.track_command(target,cmd)
            else {panic!("real mutation admission")};
        // Never send this synthetic command; inject its failed reply locally.
        h.event(&Event::WorkshopMutationResult {ticket,result:Err("synthetic lost reply".into())});
        h.unconfirmed(v.app,v.item).unwrap()
    }

    fn read(h:&mut History,v:DetailVisit,cache:&hub::Cache,now:Instant)->hub::MembershipTicket {
        let Some(Command::Hub(hub::Request::FileMembership {ticket,set_favorite:None})) =
            h.start_membership_check(v,cache,now) else {panic!("real read-only admission")};
        ticket
    }

    #[test]
    fn late_membership_on_closed_reopened_item_never_steals_other_review_focus() {
        for subscribe in [false,true] {
            for (close_first,old_result) in [ (true,Ok(false)),(true,Err("synthetic late failure".to_owned())), (false,Ok(false)),(false,Err("synthetic late failure".to_owned())) ] {
                let now=Instant::now();
                let a=visit(7,21);
                let mut cache=hub::Cache::default();
                let ctx=egui::Context::default();
                let mut bp=Box::<BigPicture>::default();
                bp.workshop.owner=a.owner;
                bp.workshop.catalog_app=a.app;
                bp.workshop.language=a.language;
                bp.workshop.detail_launch_epoch=a.launch_epoch;
                for item in [7,8] {
                    let r=bp.workshop.items.get_or_default(item);
                    r.app=a.app;r.detail_cached=true;r.creator=88;
                    r.positive_subscribed=item==8 || !subscribe;
                }
                ready(&mut bp.workshop,a,now);
                let old=unknown(&mut bp.workshop,a,subscribe);
                let tick=read(&mut bp.workshop,a,&cache,now);
                assert_eq!(subscription_action_display(None,None,Some(old)),(!subscribe,old.notice()));
                assert_eq!(old.prior_notice(),if subscribe {
                    t!("No earlier subscription confirmation.")
                } else {t!("Last confirmed: subscribed.")});

                // Close A, switch to an independently subscribed B and open
                // its real confirmation. Late A success/failure is not a B reply.
                if close_first { bp.workshop.poll_membership_check(None,&cache,now,&ctx); }
                bp.open(Page::Workshop(41,11,None),1.0);
                bp.open(Page::Workshop(41,11,Some(8)),2.0);
                let b=UnsubscribeTarget {owner:41,app:11,item:8};
                begin_unsubscribe(&mut bp,b,3.0);
                let focus=bp.focus.current;
                assert_eq!(focus,Some(UnsubscribeChoice::Cancel.focus_id(b)));
                let review=bp.workshop.confirm_unsubscribe.unwrap();
                ready(&mut bp.workshop,review.visit,now);
                cache.apply(&hub::Response::FileMembership {ticket:tick,result:old_result});
                bp.workshop.poll_membership_check(Some(review.visit),&cache,now,&ctx);
                assert_eq!(bp.workshop.confirm_unsubscribe,Some(review));
                assert_eq!(review_target(&bp,b.owner,b.app),Some(b));
                assert_eq!(bp.focus.current,focus);
                assert_eq!(bp.workshop.unsubscribe_review_available(b),Some(true));
                assert!(bp.workshop.membership_check_failed.is_none());
                assert_eq!(bp.workshop.unconfirmed(a.app,a.item),Some(old));
                assert_eq!(subscription_action_display(Some(true),None,bp.workshop.unconfirmed(b.app,b.item)),
                    (true,t!("Unsubscribe")));
                assert!(finish_unsubscribe(&mut bp,b,UnsubscribeDecision::Cancel,4.0).is_none());
                assert_eq!(bp.focus.current,Some(subscription_row(b)));
                assert!(!bp.workshop.subscription_barriers.contains_key(&(b.app,b.item)));

                // A can reopen, but its prior receipt is not proof for the
                // fresh read. Only this new exact request restores its button.
                let reopened=DetailVisit {page_epoch:22,..a};
                ready(&mut bp.workshop,reopened,now);
                let fresh=read(&mut bp.workshop,reopened,&cache,now);
                assert_ne!(fresh,tick);
                bp.workshop.poll_membership_check(Some(reopened),&cache,now,&ctx);
                assert_eq!(bp.workshop.unconfirmed(a.app,a.item),Some(old));
                assert!(bp.workshop.membership_check.is_some());
                cache.apply(&hub::Response::FileMembership {ticket:fresh,result:Ok(subscribe)});
                bp.workshop.poll_membership_check(Some(reopened),&cache,now,&ctx);
                assert!(bp.workshop.unconfirmed(a.app,a.item).is_none());
                assert_eq!(bp.workshop.is_subscribed_in_view(a.app,a.item),Some(subscribe));
                assert_eq!(subscription_action_display(Some(subscribe),None,None),
                    if subscribe {(true,t!("Unsubscribe"))} else {(false,t!("Subscribe"))});
                assert!(bp.workshop.detail(a.app,a.item).unwrap().pending.is_none());
                assert!(!bp.workshop.detail(a.app,a.item).unwrap().kept_files);
                assert_eq!(bp.workshop.is_subscribed_in_view(11,8),Some(true));
            }
        }
    }

    #[test]
    fn late_mutation_on_a_does_not_change_b_review_then_removed_b_cannot_dispatch() {
        for subscribe in [false,true] {
            for success in [false,true] {
                let mut bp=Box::<BigPicture>::default();
                let a=UnsubscribeTarget {owner:41,app:11,item:7};
                let b=UnsubscribeTarget {item:8,..a};
                bp.workshop.owner=a.owner;
                bp.workshop.catalog_app=a.app;
                bp.workshop.language="english";
                bp.workshop.detail_launch_epoch=3;
                for item in [a.item,b.item] {
                    let r=bp.workshop.items.get_or_default(item);
                    r.app=a.app;r.detail_cached=true;r.creator=88;
                    r.positive_subscribed=item==b.item || !subscribe;
                }
                let cmd=if subscribe {Command::WorkshopSubscribe {app_id:a.app,file_id:a.item}}
                    else {Command::UnsubscribeWorkshop {app_id:a.app,file_id:a.item}};
                let Some(Command::WorkshopMutation(ticket))=bp.workshop.track_command(a,cmd)
                    else {panic!("synthetic A admission")};
                bp.open(Page::Workshop(b.owner,b.app,None),1.0);
                bp.open(Page::Workshop(b.owner,b.app,Some(b.item)),2.0);
                begin_unsubscribe(&mut bp,b,3.0);
                let first=bp.workshop.confirm_unsubscribe.unwrap();
                let focus=bp.focus.current;
                bp.workshop.event(&Event::WorkshopMutationResult {ticket,
                    result:if success {Ok(())} else {Err("synthetic lost reply".into())}});
                assert_eq!(bp.workshop.confirm_unsubscribe,Some(first));
                assert_eq!(bp.focus.current,focus);
                assert_eq!(review_target(&bp,b.owner,b.app),Some(b));
                assert_eq!(bp.workshop.unsubscribe_review_available(b),Some(true));
                assert_eq!(bp.workshop.is_subscribed_in_view(b.app,b.item),Some(true));
                assert!(bp.workshop.unconfirmed(b.app,b.item).is_none());
                assert_eq!(bp.workshop.is_subscribed_in_view(a.app,a.item),
                    if success {Some(subscribe)}else{None});
                assert!(finish_unsubscribe(&mut bp,b,UnsubscribeDecision::Cancel,4.0).is_none());
                assert_eq!(bp.focus.current,Some(subscription_row(b)));
                begin_unsubscribe(&mut bp,b,5.0);
                assert_ne!(bp.workshop.confirm_unsubscribe.unwrap().visit,first.visit);

                // Duplicate A outcome after reentry has no authority. Removal
                // of B itself retires the current review; old Keep cannot send.
                let fresh=bp.workshop.confirm_unsubscribe;
                bp.workshop.event(&Event::WorkshopMutationResult {ticket,
                    result:if success {Err("synthetic late duplicate".into())}else{Ok(())}});
                assert_eq!(bp.workshop.confirm_unsubscribe,fresh);
                bp.workshop.retire_item_visibility(b.app,b.item,hub::WorkshopItemFailure::Missing);
                assert!(review_target(&bp,b.owner,b.app).is_none());
                assert!(bp.workshop.confirm_unsubscribe.is_none());
                assert!(bp.workshop.items.get(&b.item).is_none());
                assert!(finish_unsubscribe(&mut bp,b,UnsubscribeDecision::Send(
                    Command::UnsubscribeWorkshop {app_id:b.app,file_id:b.item}),6.0).is_none());
                assert!(!bp.workshop.subscription_barriers.contains_key(&(b.app,b.item)));
            }
        }
    }
    #[test]
    fn removed_item_and_offline_retire_membership_check_without_restoring_button() {
        for offline in [false,true] {
            let now=Instant::now();
            let v=visit(7,21);
            let mut h=History::default();
            h.owner=v.owner;h.catalog_app=v.app;h.language=v.language;h.detail_launch_epoch=v.launch_epoch;
            let row=h.items.get_or_default(v.item);
            row.app=v.app;row.detail_cached=true;row.creator=88;row.positive_subscribed=true;
            ready(&mut h,v,now);
            let original=unknown(&mut h,v,false);
            let mut cache=hub::Cache::default();
            let tick=read(&mut h,v,&cache,now);
            if offline {
                h.disconnected=true; // actor's offline state in this isolated fixture
            } else {
                h.retire_item_visibility(v.app,v.item,hub::WorkshopItemFailure::Missing);
            }
            cache.apply(&hub::Response::FileMembership {ticket:tick,result:Ok(false)});
            h.poll_membership_check(Some(v),&cache,now,&egui::Context::default());
            assert!(h.membership_check.is_none());
            assert!(h.membership_check_failed.is_none());
            assert!(h.start_membership_check(v,&cache,now).is_none());
            assert_eq!(h.subscription_barriers.get(&(v.app,v.item)).unwrap().unconfirmed,Some(original));
            if !offline {assert!(h.items.get(&v.item).is_none());}
            assert!(h.track_command(UnsubscribeTarget {owner:v.owner,app:v.app,item:v.item},
                Command::WorkshopSubscribe {app_id:v.app,file_id:v.item}).is_none());
        }
    }
}
