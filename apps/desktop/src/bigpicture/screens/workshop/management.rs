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

#[cfg(test)]
mod m56c_provider_scope_regression {
    use super::*;

    fn visit(app: u32, item: u64, page_epoch: u64) -> DetailVisit {
        DetailVisit {
            owner: 41,
            launch_epoch: 3,
            app,
            item,
            language: "english",
            page_epoch,
            parent: None,
        }
    }

    fn target(visit: DetailVisit) -> hub::MembershipTarget {
        hub::MembershipTarget {
            owner: visit.owner,
            app: visit.app,
            creator: 88,
            file: visit.item,
            kind: hub::FileKind::Items,
        }
    }

    fn unconfirmed(visit: DetailVisit) -> Unconfirmed {
        Unconfirmed {
            request: WorkshopMutationTicket::new(visit.owner, visit.app, visit.item, false)
                .unwrap(),
            prior: PriorReceipt {
                subscription: Some(true),
                kept_files: false,
            },
        }
    }

    fn visible_ids(rows: &[(u64, DependencyEvidence)], filter: DependencyFilter) -> Vec<u64> {
        // Matches the projection in the subscriptions painter: a local filter
        // over accepted rows, not a replacement for a provider total or target.
        rows.iter()
            .filter_map(|&(id, evidence)| filter.matches(evidence).then_some(id))
            .collect()
    }

    #[test]
    fn game_switch_and_filtered_row_replacement_keep_the_original_read_scoped() {
        let now = Instant::now();
        let missing = DependencyEvidence::classify(true, false, true);
        let unknown = DependencyEvidence::classify(false, false, true);
        let ready = DependencyEvidence::classify(false, true, false);
        let first_page = [(71, missing), (72, unknown), (73, ready)];
        let refreshed_page = [(74, missing), (71, ready), (72, unknown)];
        let first = visible_ids(&first_page, DependencyFilter::Missing);
        let refreshed = visible_ids(&refreshed_page, DependencyFilter::Missing);
        assert_eq!(first, [71]);
        assert_eq!(refreshed, [74]);
        assert_eq!(visible_ids(&refreshed_page, DependencyFilter::Unknown), [72]);
        assert_eq!(visible_ids(&refreshed_page, DependencyFilter::All), [74, 71, 72]);

        let a = visit(11, first[0], 21);
        let b = visit(12, refreshed[0], 22);
        let original = unconfirmed(a);
        let cache = hub::Cache::default();
        let ticket = cache
            .membership_ticket(target(a), hub::MembershipList::Subscriptions)
            .unwrap();
        let check = MembershipCheck::new(
            a, target(a), original, ticket, cache.membership_epoch(), now,
        );
        assert!(check.matches(Some(a), Some(target(a)), Some(original), cache.membership_epoch()));
        // Matching row/count does not let the refreshed visible replacement
        // stand in for the detail target, including before navigation settles.
        assert!(!check.matches(Some(a), Some(target(b)), Some(original), cache.membership_epoch()));
        assert!(!check.matches(Some(b), Some(target(b)), Some(unconfirmed(b)), cache.membership_epoch()));
        assert!(!check.matches(None, None, None, cache.membership_epoch()));
        let reopened = DetailVisit { page_epoch: 23, ..a };
        assert!(!check.matches(Some(reopened), Some(target(a)), Some(original), cache.membership_epoch()));
        let next_cache = hub::Cache::default();
        assert!(!check.matches(Some(a), Some(target(a)), Some(original), next_cache.membership_epoch()));
    }

    #[test]
    fn provider_error_and_late_duplicate_leave_explicit_retry_independent() {
        let a = visit(11, 71, 23);
        let t = target(a);
        let prior = unconfirmed(a);
        let now = Instant::now();
        let mut cache = hub::Cache::default();
        let epoch = cache.membership_epoch();
        let ticket = cache.membership_ticket(t, hub::MembershipList::Subscriptions).unwrap();
        let failed = MembershipCheck::new(a, t, prior, ticket, epoch, now);
        let failure = Err("synthetic provider unavailable".to_owned());
        cache.apply(&hub::Response::FileMembership { ticket, result: failure.clone() });
        assert_eq!(cache.membership_receipt(&failed.ticket), Some(&failure));
        // A duplicate for the failed read must not become a new confirmation.
        cache.apply(&hub::Response::FileMembership { ticket, result: Ok(false) });
        assert_eq!(cache.membership_receipt(&failed.ticket), Some(&failure));
        assert_eq!(prior.prior_notice(), t!("Last confirmed: subscribed."));
        assert!(prior.is_unsubscribe());

        let retry = cache.membership_ticket(t, hub::MembershipList::Subscriptions).unwrap();
        let wrong_list = cache.membership_ticket(t, hub::MembershipList::Favorites).unwrap();
        let next = MembershipCheck::new(a, t, prior, retry, epoch, now + Duration::from_secs(1));
        assert_ne!(failed.ticket, next.ticket);
        assert_ne!(retry, wrong_list);
        cache.apply(&hub::Response::FileMembership { ticket: wrong_list, result: Ok(false) });
        assert_eq!(cache.membership_receipt(&next.ticket), None);
        assert_eq!(cache.membership_receipt(&failed.ticket), Some(&failure));

        cache.apply(&hub::Response::FileMembership { ticket: retry, result: Ok(true) });
        assert_eq!(cache.membership_receipt(&next.ticket), Some(&Ok(true)));
        assert_eq!(cache.membership_receipt(&failed.ticket), Some(&failure));
        assert!(next.matches(Some(a), Some(t), Some(prior), epoch));
        assert_eq!(failed.remaining(now + Duration::from_secs(20)), None);
        assert_eq!(next.remaining(now + Duration::from_secs(20)), Some(Duration::from_secs(1)));
    }
}
