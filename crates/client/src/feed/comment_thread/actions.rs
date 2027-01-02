// SPDX-License-Identifier: MIT
//! Only UserStatusPublished top-level reply and whole-thread rating.
//! A read is never an action grant. The caller must present a server-fresh
//! review, explicitly confirm it once on the same actor/visit, and read back
//! the result. No anonymous path, arbitrary method, retry or optimistic state.
use super::*;
use std::time::Instant;

const REPLY_METHOD: &str = "Community.PostCommentToThread#1";
const RATE_METHOD: &str = "Community.RateCommentThread#1";
const OFFER_TTL: Duration = Duration::from_secs(15);

/// Explicit UI intent, not a wire command. The review stage is read-only.
/// Only top-level replies and setting the whole status thread's own upvote.
pub enum FriendThreadIntent {
    Reply(String),
    SetUpvoted(bool),
}
impl FriendThreadIntent {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Reply(text) => {
                !text.trim().is_empty()
                    && text.len() <= 4000
                    && text.chars().count() <= 1000
                    && text
                        .chars()
                        .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            }
            Self::SetUpvoted(_) => true,
        }
    }
}

/// No server error text or submitted text in the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendThreadActionError {
    Unavailable,
    Changed,
    Unverified,
    Retired,
}
use FriendThreadActionError as Error;

impl From<Failure> for Error {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Unavailable => Self::Unavailable,
            Failure::PageChanged => Self::Changed,
            Failure::Unverified | Failure::OlderPageTimeout => Self::Unverified,
            Failure::Retired => Self::Retired,
        }
    }
}

/// Authoritative fresh readback only. Neither response increments a local
/// count nor implies success of a different status/comment or old visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendThreadActionEffect {
    ReplyPosted { comment_id: u64, total: u32 },
    RatingChanged { upvoted: bool, upvotes: u32 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FriendThreadRating {
    pub upvoted: bool,
    pub upvotes: u32,
}

#[derive(Clone, PartialEq, Message)]
struct PostComment {
    #[prost(fixed64, optional, tag = "1")]
    actor: Option<u64>,
    #[prost(int32, optional, tag = "2")]
    kind: Option<i32>,
    #[prost(fixed64, optional, tag = "3")]
    feature: Option<u64>,
    #[prost(string, optional, tag = "6")]
    text: Option<String>,
    // No feature2, parent, suppression, report or hidden flag.
}
#[derive(Clone, PartialEq, Message)]
struct PostReply {
    #[prost(fixed64, optional, tag = "1")]
    comment: Option<u64>,
    #[prost(fixed64, optional, tag = "2")]
    thread: Option<u64>,
    #[prost(int32, optional, tag = "3")]
    count: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    upvotes: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct RateThread {
    #[prost(string, optional, tag = "1")]
    kind: Option<String>,
    #[prost(uint64, optional, tag = "2")]
    actor: Option<u64>,
    #[prost(uint64, optional, tag = "3")]
    feature: Option<u64>,
    #[prost(bool, optional, tag = "6")]
    rate_up: Option<bool>,
    // No comment ID, feature2 or notification controls.
}
#[derive(Clone, PartialEq, Message)]
struct RateReply {
    #[prost(uint64, optional, tag = "1")]
    comment: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    thread: Option<u64>,
    #[prost(uint32, optional, tag = "3")]
    count: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    upvotes: Option<u32>,
    #[prost(bool, optional, tag = "5")]
    has_upvoted: Option<bool>,
}

struct Witness {
    thread: u64,
    total: u32,
    can_post: Option<bool>,
    rating: Option<FriendThreadRating>,
    page: FriendThreadPage,
}
impl Witness {
    fn from_wire(target: &FriendStatusThread, body: WirePage) -> Result<Self, Error> {
        let thread = body
            .thread_id
            .filter(|v| *v != 0)
            .ok_or(Error::Unverified)?;
        let total = body
            .total
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Error::Unverified)?;
        let can_post = body.can_post;
        let rating = body
            .user_upvoted
            .zip(body.upvotes.and_then(|n| u32::try_from(n).ok()))
            .filter(|(upvoted, upvotes)| !*upvoted || *upvotes > 0)
            .map(|(upvoted, upvotes)| FriendThreadRating { upvoted, upvotes });
        let page = checked_page(target, None, body)?;
        Ok(Self {
            thread,
            total,
            can_post,
            rating,
            page,
        })
    }
    fn allows(&self, intent: &FriendThreadIntent) -> Result<(), Error> {
        if !intent.valid() {
            return Err(Error::Unavailable);
        }
        match intent {
            FriendThreadIntent::Reply(_) if self.can_post == Some(true) => Ok(()),
            FriendThreadIntent::Reply(_) => Err(Error::Unavailable),
            // Can_post is unrelated to rating. Explicit actor's own state
            // plus separately validated current friend/adult policy is needed;
            // the actual authenticated server remains the final authority.
            FriendThreadIntent::SetUpvoted(want) => match self.rating {
                Some(r) if r.upvoted != *want => Ok(()),
                Some(_) => Err(Error::Changed),
                None => Err(Error::Unavailable),
            },
        }
    }
}

/// Move-only, never obtainable from a public cached page or guessed count.
pub(crate) struct PreparedAction {
    target: FriendStatusThread,
    intent: FriendThreadIntent,
    thread: u64,
    rating: Option<FriendThreadRating>,
    expires: Instant,
}
impl PreparedAction {
    fn new(
        target: &FriendStatusThread,
        intent: FriendThreadIntent,
        witness: &Witness,
    ) -> Result<Self, Error> {
        witness.allows(&intent)?;
        Ok(Self {
            target: target.clone(),
            intent,
            thread: witness.thread,
            rating: witness.rating,
            expires: Instant::now() + OFFER_TTL,
        })
    }
    pub(crate) fn intent(&self) -> &FriendThreadIntent {
        &self.intent
    }
    pub(crate) fn rating(&self) -> Option<FriendThreadRating> {
        self.rating
    }
    pub(crate) fn expires(&self) -> Instant {
        self.expires
    }
    pub(crate) fn matches(&self, target: &FriendStatusThread) -> bool {
        self.target == *target && Instant::now() < self.expires
    }
    fn recheck(&self, target: &FriendStatusThread, witness: &Witness) -> Result<(), Error> {
        if !self.matches(target) {
            return Err(Error::Retired);
        }
        if witness.thread != self.thread {
            return Err(Error::Changed);
        }
        witness.allows(&self.intent)?;
        if matches!(&self.intent, FriendThreadIntent::SetUpvoted(_))
            && witness.rating.map(|r| r.upvoted) != self.rating.map(|r| r.upvoted)
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

pub(crate) enum ActionPhase {
    Prepare(FriendThreadIntent),
    Confirm(PreparedAction),
}
pub(crate) enum ActionResult {
    Review(PreparedAction),
    Confirmed(FriendThreadActionEffect),
}

enum Mutation {
    Reply(PostComment),
    Rate(RateThread),
}
enum MutationReceipt {
    Reply(PostReply),
    Rate(RateReply),
}
fn mutation(target: &FriendStatusThread, intent: &FriendThreadIntent) -> Mutation {
    match intent {
        FriendThreadIntent::Reply(text) => Mutation::Reply(PostComment {
            actor: Some(target.actor),
            kind: Some(STATUS_THREAD as i32),
            feature: Some(u64::from(target.post_id)),
            text: Some(text.clone()),
        }),
        FriendThreadIntent::SetUpvoted(want) => Mutation::Rate(RateThread {
            kind: Some("UserStatusPublished".into()),
            actor: Some(target.actor),
            feature: Some(u64::from(target.post_id)),
            rate_up: Some(*want),
        }),
    }
}
enum WriteProof {
    Reply(u64),
    Rate(bool),
}
fn match_receipt(
    prepared: &PreparedAction,
    before: &Witness,
    receipt: MutationReceipt,
) -> Result<WriteProof, Error> {
    match (&prepared.intent, receipt) {
        (FriendThreadIntent::Reply(_), MutationReceipt::Reply(body)) => {
            let comment = body
                .comment
                .filter(|id| *id != 0)
                .ok_or(Error::Unverified)?;
            if body.thread != Some(before.thread)
                || body.count.is_some_and(|n| n <= 0)
                || body.upvotes.is_some_and(|n| n < 0)
                || before.page.comments.iter().any(|row| row.id == comment)
            {
                return Err(Error::Unverified);
            }
            Ok(WriteProof::Reply(comment))
        }
        (FriendThreadIntent::SetUpvoted(want), MutationReceipt::Rate(body))
            if matches!(body.comment, None | Some(0))
                && body.thread == Some(before.thread)
                && body.has_upvoted == Some(*want)
                && body.upvotes.is_some_and(|n| !*want || n > 0) =>
        {
            Ok(WriteProof::Rate(*want))
        }
        _ => Err(Error::Unverified),
    }
}
fn verify_effect(
    target: &FriendStatusThread,
    prepared: &PreparedAction,
    proof: WriteProof,
    after: &Witness,
) -> Result<FriendThreadActionEffect, Error> {
    if after.thread != prepared.thread {
        return Err(Error::Unverified);
    }
    match (&prepared.intent, proof) {
        (FriendThreadIntent::Reply(text), WriteProof::Reply(comment_id))
            if after.page.comments.iter().any(|row| {
                row.id == comment_id
                    && row.author == target.view.viewer
                    && row.text.as_str() == text.as_str()
            }) =>
        {
            Ok(FriendThreadActionEffect::ReplyPosted {
                comment_id,
                total: after.total,
            })
        }
        (FriendThreadIntent::SetUpvoted(want), WriteProof::Rate(actual)) if actual == *want => {
            match after.rating {
                Some(r) if r.upvoted == actual => Ok(FriendThreadActionEffect::RatingChanged {
                    upvoted: actual,
                    upvotes: r.upvotes,
                }),
                _ => Err(Error::Unverified),
            }
        }
        _ => Err(Error::Unverified),
    }
}

async fn run<Live, Read, RF, Write, WF>(
    target: &FriendStatusThread,
    phase: ActionPhase,
    live: Live,
    mut read: Read,
    write: Write,
) -> Result<ActionResult, Error>
where
    Live: Fn() -> bool,
    Read: FnMut() -> RF,
    RF: Future<Output = Result<Witness, Error>>,
    Write: FnOnce(Mutation) -> WF,
    WF: Future<Output = Result<MutationReceipt, Error>>,
{
    if !live() {
        return Err(Error::Retired);
    }
    if matches!(&phase, ActionPhase::Prepare(intent) if !intent.valid())
        || matches!(&phase, ActionPhase::Confirm(offer) if !offer.matches(target))
    {
        return Err(Error::Unavailable);
    }
    let before = read().await;
    if !live() {
        return Err(Error::Retired);
    }
    let before = before?;
    let prepared = match phase {
        ActionPhase::Prepare(intent) => {
            return PreparedAction::new(target, intent, &before).map(ActionResult::Review);
        }
        ActionPhase::Confirm(prepared) => prepared,
    };
    prepared.recheck(target, &before)?;
    if !live() {
        return Err(Error::Retired);
    }
    // The only write site. No retry even on a timeout, lost receipt, stale
    // offer, response error or readback mismatch.
    let answer = write(mutation(target, &prepared.intent)).await;
    if !live() {
        return Err(Error::Retired);
    }
    let proof = match_receipt(&prepared, &before, answer?)?;
    if !live() {
        return Err(Error::Retired);
    }
    let after = read().await;
    if !live() {
        return Err(Error::Retired);
    }
    // A successful service response without current exact readback is still
    // uncertain, not a reject that encourages automatically resubmitting.
    let after = after.map_err(|_| Error::Unverified)?;
    verify_effect(target, &prepared, proof, &after).map(ActionResult::Confirmed)
}

async fn read_witness(
    conn: &Connection,
    target: &FriendStatusThread,
    live: &impl Fn() -> bool,
) -> Result<Witness, Error> {
    if !live() {
        return Err(Error::Retired);
    }
    let post = cm_read(
        conn,
        target.view.viewer,
        POST_METHOD,
        &CPlayerGetPostedStatusRequest {
            steamid: Some(target.actor),
            postid: Some(u64::from(target.post_id)),
        },
    )
    .await;
    if !live() {
        return Err(Error::Retired);
    }
    verify_visible_status(post?, target)?;
    let body = cm_read(
        conn,
        target.view.viewer,
        THREAD_METHOD,
        &thread_request(target, 0),
    )
    .await;
    if !live() {
        return Err(Error::Retired);
    }
    Witness::from_wire(target, body?)
}

/// Polled only by the actual Online actor (not spawned); the current
/// visit + adult family + exact relationship + actor connection are checked
/// by that actor and this worker at EVERY request boundary.
pub(crate) async fn perform_friend_thread_action(
    conn: &Connection,
    target: &FriendStatusThread,
    phase: ActionPhase,
    current: impl Fn() -> bool,
) -> Result<ActionResult, Error> {
    let live = || {
        current()
            && !conn.is_closed()
            && conn.is_logged_on()
            && conn.steam_id() == target.view.viewer
    };
    let gate = &live;
    run(
        target,
        phase,
        gate,
        || read_witness(conn, target, gate),
        move |req| async move {
            if !gate() {
                return Err(Error::Retired);
            }
            match req {
                Mutation::Reply(req) => cm_read(conn, target.view.viewer, REPLY_METHOD, &req)
                    .await
                    .map(MutationReceipt::Reply)
                    .map_err(Error::from),
                Mutation::Rate(req) => cm_read(conn, target.view.viewer, RATE_METHOD, &req)
                    .await
                    .map(MutationReceipt::Rate)
                    .map_err(Error::from),
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, collections::VecDeque, future::ready};
    fn target() -> FriendStatusThread {
        FriendStatusThread::for_status(
            FriendThreadView {
                viewer: model::account_to_steam_id(21),
                login_generation: 2,
                link_generation: 2,
                access_generation: 3,
                reader_visit: 4,
                language: "english".into(),
            },
            model::account_to_steam_id(22),
            101,
            42,
        )
        .unwrap()
    }
    fn witness(
        target: &FriendStatusThread,
        allowed: Option<bool>,
        up: Option<bool>,
        votes: Option<i32>,
        reply: bool,
    ) -> Witness {
        Witness::from_wire(
            target,
            WirePage {
                comments: if reply {
                    vec![WireComment {
                        id: Some(66),
                        author: Some(target.view.viewer),
                        timestamp: Some(7),
                        text: Some("synthetic reply".into()),
                        hidden: None,
                        hidden_by_user: None,
                        deleted: None,
                    }]
                } else {
                    vec![]
                },
                actor: Some(target.actor),
                thread_id: Some(55),
                start: Some(0),
                count: Some(if reply { 1 } else { 0 }),
                total: Some(if reply { 1 } else { 0 }),
                kind: Some(STATUS_THREAD),
                feature: Some(u64::from(target.post_id)),
                feature2: None,
                can_post: allowed,
                user_upvoted: up,
                upvotes: votes,
            },
        )
        .unwrap()
    }
    fn reply() -> FriendThreadIntent {
        FriendThreadIntent::Reply("synthetic reply".into())
    }
    fn post_ack() -> MutationReceipt {
        MutationReceipt::Reply(PostReply {
            comment: Some(66),
            thread: Some(55),
            count: Some(1),
            upvotes: Some(0),
        })
    }
    #[test]
    fn w52_friend_action_wire_top_level_and_whole_thread_only() {
        let target = target();
        let Mutation::Reply(req) = mutation(&target, &reply()) else {
            panic!("wrong method");
        };
        assert_eq!(req.actor, Some(target.actor));
        assert_eq!(req.kind, Some(15));
        assert_eq!(req.feature, Some(101));
        let mut exact = vec![0x09];
        exact.extend(target.actor.to_le_bytes());
        exact.extend([0x10, 15, 0x19]);
        exact.extend(101u64.to_le_bytes());
        exact.extend([0x32, 15]);
        exact.extend(b"synthetic reply");
        assert_eq!(req.encode_to_vec(), exact);
        let Mutation::Rate(req) = mutation(&target, &FriendThreadIntent::SetUpvoted(false)) else {
            panic!("wrong method");
        };
        // Compare exact independent wire tags including the explicit false;
        // no feature2/comment ID field and no untrusted method or URL.
        fn varint(mut n: u64, out: &mut Vec<u8>) {
            while n >= 128 {
                out.push((n as u8 & 0x7f) | 0x80);
                n >>= 7;
            }
            out.push(n as u8);
        }
        let mut exact = vec![0x0a, 19];
        exact.extend(b"UserStatusPublished");
        exact.push(0x10);
        varint(target.actor, &mut exact);
        exact.extend([0x18, 101, 0x30, 0]);
        assert_eq!(req.encode_to_vec(), exact);
    }
    #[tokio::test]
    async fn w52_friend_action_prepare_read_only_reply_confirm_once_and_readback() {
        let target = target();
        let writes = Cell::new(0);
        let prepared = run(
            &target,
            ActionPhase::Prepare(reply()),
            || true,
            || ready(Ok(witness(&target, Some(true), None, None, false))),
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(post_ack()))
            },
        )
        .await
        .unwrap();
        let ActionResult::Review(offer) = prepared else {
            panic!("not review")
        };
        assert_eq!(writes.get(), 0);
        let mut reads = VecDeque::from([
            witness(&target, Some(true), None, None, false),
            witness(&target, Some(true), None, None, true),
        ]);
        let result = run(
            &target,
            ActionPhase::Confirm(offer),
            || true,
            || ready(Ok(reads.pop_front().unwrap())),
            |req| {
                assert!(matches!(req, Mutation::Reply(_)));
                writes.set(writes.get() + 1);
                ready(Ok(post_ack()))
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            ActionResult::Confirmed(FriendThreadActionEffect::ReplyPosted {
                comment_id: 66,
                total: 1
            })
        ));
        assert_eq!(writes.get(), 1);
        assert!(reads.is_empty());
    }
    #[tokio::test]
    async fn w52_friend_action_rating_requires_own_state_not_can_post_and_readback_count() {
        let target = target();
        for (from, to) in [(false, true), (true, false)] {
            let writes = Cell::new(0);
            // A verified reply denial must neither authorize nor forbid a
            // separately known whole-thread toggle.
            let before = witness(
                &target,
                Some(false),
                Some(from),
                Some(if from { 2 } else { 1 }),
                false,
            );
            let prepared =
                PreparedAction::new(&target, FriendThreadIntent::SetUpvoted(to), &before).unwrap();
            let mut reads = VecDeque::from([
                before,
                witness(
                    &target,
                    Some(false),
                    Some(to),
                    Some(if to { 3 } else { 1 }),
                    false,
                ),
            ]);
            let result = run(
                &target,
                ActionPhase::Confirm(prepared),
                || true,
                || ready(Ok(reads.pop_front().unwrap())),
                |req| {
                    assert!(matches!(req,Mutation::Rate(r) if r.rate_up==Some(to)));
                    writes.set(writes.get() + 1);
                    ready(Ok(MutationReceipt::Rate(RateReply {
                        comment: None,
                        thread: Some(55),
                        count: None,
                        upvotes: Some(2),
                        has_upvoted: Some(to),
                    })))
                },
            )
            .await
            .unwrap();
            assert!(
                matches!(result,ActionResult::Confirmed(FriendThreadActionEffect::RatingChanged{upvoted,upvotes})
                if upvoted==to && upvotes==if to {3}else{1})
            );
            assert_eq!(writes.get(), 1);
        }
        assert!(matches!(
            PreparedAction::new(
                &target,
                FriendThreadIntent::SetUpvoted(true),
                &witness(&target, Some(true), None, Some(0), false)
            ),
            Err(Error::Unavailable)
        ));
        assert!(matches!(
            PreparedAction::new(
                &target,
                reply(),
                &witness(&target, Some(false), Some(false), Some(0), false)
            ),
            Err(Error::Unavailable)
        ));
    }
    #[tokio::test]
    async fn w52_friend_action_stale_denied_and_ambiguous_never_retries() {
        let target = target();
        for mode in 0..9 {
            let initial = witness(&target, Some(true), Some(false), Some(1), false);
            let mut offer = PreparedAction::new(&target, reply(), &initial).unwrap();
            if mode == 0 {
                offer.expires = Instant::now();
            }
            if mode == 1 {
                offer.target.post_id = 102;
            }
            let live = Cell::new(true);
            let writes = Cell::new(0);
            let reads = Cell::new(0);
            let result = run(
                &target,
                ActionPhase::Confirm(offer),
                || live.get(),
                || {
                    reads.set(reads.get() + 1);
                    let mut next = witness(&target, Some(mode != 2), Some(false), Some(1), false);
                    if mode == 3 {
                        next.thread = 99;
                    }
                    ready(Ok(next))
                },
                |_| {
                    writes.set(writes.get() + 1);
                    if mode == 4 {
                        live.set(false);
                        return ready(Ok(post_ack()));
                    }
                    if mode == 5 {
                        return ready(Err(Error::Unverified));
                    }
                    if mode == 7 {
                        return ready(Ok(MutationReceipt::Reply(PostReply {
                            comment: Some(66),
                            thread: Some(99),
                            count: Some(1),
                            upvotes: Some(0),
                        })));
                    }
                    if mode == 8 {
                        return ready(Err(Error::Unavailable));
                    }
                    ready(Ok(post_ack()))
                },
            )
            .await;
            assert!(result.is_err(), "mode {mode}");
            assert_eq!(writes.get(), if mode >= 4 { 1 } else { 0 }, "mode {mode}");
            assert_eq!(
                reads.get(),
                if mode <= 1 {
                    0
                } else if mode == 6 {
                    2
                } else {
                    1
                },
                "mode {mode}"
            );
        }
    }

    #[tokio::test]
    async fn m46r_feed_reply_retires_old_older_page_and_does_not_duplicate() {
        let target = target();
        let writes = Cell::new(0);
        let post = |start, total, ids: &[u64]| {
            let mut wire = WirePage {
                actor: Some(target.actor),
                thread_id: Some(55),
                start: Some(start),
                count: Some(ids.len() as i32),
                total: Some(total),
                kind: Some(STATUS_THREAD),
                feature: Some(u64::from(target.post_id)),
                can_post: Some(true),
                ..Default::default()
            };
            wire.comments = ids
                .iter()
                .map(|&id| WireComment {
                    id: Some(id),
                    author: Some(if id == 66 {
                        target.view.viewer
                    } else {
                        target.actor
                    }),
                    timestamp: Some(7),
                    text: Some(
                        if id == 66 {
                            "synthetic reply"
                        } else {
                            "same second"
                        }
                        .into(),
                    ),
                    ..Default::default()
                })
                .collect();
            wire
        };
        let old_head: Vec<_> = (101..=116).rev().collect();
        let before = || post(0, 18, &old_head);
        let mut new_head = vec![66];
        new_head.extend_from_slice(&old_head[..15]);
        let old_first = checked_page(&target, None, before()).unwrap();
        let old_cursor = old_first.next.unwrap();
        let old_tail = read_scoped(
            &target,
            Some(&old_cursor),
            || true,
            |req| {
                assert_eq!(req.steamid, Some(target.actor));
                assert_eq!(req.postid, Some(u64::from(target.post_id)));
                ready(Ok(CPlayerGetPostedStatusResponse {
                    accountid: Some(model::steam_id_to_account(target.actor)),
                    postid: Some(u64::from(target.post_id)),
                    status_text: Some("fixture parent".into()),
                    appid: Some(target.app),
                    ..Default::default()
                }))
            },
            |req| {
                assert_eq!(req.start, Some(15));
                ready(Ok(post(15, 18, &[101, 100, 99])))
            },
        )
        .await
        .unwrap();
        assert_eq!(
            old_tail
                .comments
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [100, 99]
        );
        let retired = FriendThreadReceipt {
            owner: target.clone(),
            attempt: 10,
            result: Ok(old_tail),
            confirmed_withdrawal: false,
        };
        let prepare = || {
            run(
                &target,
                ActionPhase::Prepare(reply()),
                || true,
                || ready(Witness::from_wire(&target, before())),
                |_| {
                    writes.set(writes.get() + 1);
                    ready(Ok(post_ack()))
                },
            )
        };
        let ActionResult::Review(cancelled) = prepare().await.unwrap() else {
            panic!("prepare is read-only");
        };
        assert!(matches!(
            run(
                &target,
                ActionPhase::Confirm(cancelled),
                || false,
                || ready(Witness::from_wire(&target, before())),
                |_| {
                    writes.set(writes.get() + 1);
                    ready(Ok(post_ack()))
                }
            )
            .await,
            Err(Error::Retired)
        ));
        assert_eq!(writes.get(), 0);
        let ActionResult::Review(offer) = prepare().await.unwrap() else {
            panic!("prepare is read-only");
        };
        let mut reads = VecDeque::from([before(), post(0, 19, &new_head)]);
        let result = run(&target, ActionPhase::Confirm(offer), || true,
                || ready(Witness::from_wire(&target, reads.pop_front().unwrap())),
                |mutation| {
                    assert!(matches!(mutation, Mutation::Reply(req) if req.text.as_deref() == Some("synthetic reply")));
                    writes.set(writes.get() + 1);
                    ready(Ok(MutationReceipt::Reply(PostReply {
                        comment: Some(66),
                        thread: Some(55),
                        count: Some(19),
                        upvotes: Some(0),
                    })))
                }).await.unwrap();
        assert!(matches!(
            result,
            ActionResult::Confirmed(FriendThreadActionEffect::ReplyPosted {
                comment_id: 66,
                total: 19
            })
        ));
        assert_eq!(writes.get(), 1);
        assert!(reads.is_empty());
        assert!(retired.into_current(Some((&target, 11))).is_none());
        let updated_tail = || post(15, 19, &[102, 101, 100, 99]);
        assert!(matches!(
            checked_page(&target, Some(&old_cursor), updated_tail()),
            Err(Failure::PageChanged)
        ));
        let mut first = checked_page(&target, None, post(0, 19, &new_head)).unwrap();
        let cursor = first.next.take().unwrap();
        let tail = checked_page(&target, Some(&cursor), updated_tail()).unwrap();
        assert!(tail.next.is_none());
        first.comments.extend(tail.comments);
        let mut expected = vec![66];
        expected.extend((99..=116).rev());
        assert_eq!(
            first.comments.iter().map(|row| row.id).collect::<Vec<_>>(),
            expected
        );
    }


    #[test]
    fn m49u_same_post_refresh_retires_pending_confirmation_and_old_page() {
        use std::{
            future::{Future, poll_fn},
            task::{Context, Poll, Waker},
        };

        let target = target();
        let live_attempt = Cell::new(10u64);
        let witness_ready = Cell::new(false);
        let witness_reads = Cell::new(0);
        let writes = Cell::new(0);
        let initial = witness(&target, Some(true), None, None, false);
        let offer = PreparedAction::new(&target, reply(), &initial).unwrap();

        let mut previous_confirm = std::pin::pin!(run(
            &target, ActionPhase::Confirm(offer), || live_attempt.get() == 10,
            || {
                witness_reads.set(witness_reads.get() + 1);
                poll_fn(|_| {
                    if witness_ready.get() {
                        Poll::Ready(Ok(witness(&target, Some(true), None, None, false)))
                    } else {
                        Poll::Pending
                    }
                })
            },
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(post_ack()))
            },
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(previous_confirm.as_mut().poll(&mut cx).is_pending());
        assert_eq!(witness_reads.get(), 1);
        assert_eq!(writes.get(), 0);

        let old_wire = |start, ids: [u64; 2]| WirePage {
            actor: Some(target.actor), thread_id: Some(55), start: Some(start),
            count: Some(2), total: Some(3), kind: Some(STATUS_THREAD),
            feature: Some(u64::from(target.post_id)), can_post: Some(true),
            comments: ids.into_iter().map(|id| WireComment {
                id: Some(id), author: Some(target.actor), timestamp: Some(7),
                text: Some(format!("synthetic row {id}")), ..Default::default()
            }).collect(),
            ..Default::default()
        };
        let cursor = checked_page(&target, None, old_wire(0, [17, 16]))
            .unwrap().next.unwrap();
        let tail = checked_page(&target, Some(&cursor), old_wire(1, [16, 15])).unwrap();

        // Two consecutive admissions for the exact same target, not an
        // account/thread/visit change. Only the current attempt may project.
        live_attempt.set(11);
        let superseded_head = checked_page(&target, None, old_wire(0, [19, 18])).unwrap();
        live_attempt.set(12);
        let current = Some((&target, live_attempt.get()));
        for (attempt, page) in [(10, tail), (11, superseded_head)] {
            assert!(FriendThreadReceipt {
                owner: target.clone(), attempt, result: Ok(page),
                confirmed_withdrawal: false,
            }.into_current(current).is_none());
        }
        let fresh_page = checked_page(&target, None, old_wire(0, [20, 17])).unwrap();
        let current_page = FriendThreadReceipt {
            owner: target.clone(), attempt: 12, result: Ok(fresh_page),
            confirmed_withdrawal: false,
        }.into_current(current).unwrap().unwrap();
        assert_eq!(
            current_page.comments.iter().map(|row| row.id).collect::<Vec<_>>(),
            [20, 17],
        );

        let new_draft = "new synthetic reply\nsecond line";
        let mut fresh = std::pin::pin!(run(
            &target, ActionPhase::Prepare(FriendThreadIntent::Reply(new_draft.into())),
            || live_attempt.get() == 12,
            || ready(Ok(witness(&target, Some(true), None, None, false))),
            |_| { writes.set(writes.get() + 1); ready(Ok(post_ack())) },
        ));
        let Poll::Ready(Ok(ActionResult::Review(review))) = fresh.as_mut().poll(&mut cx) else {
            panic!("fresh draft needs an independent read-only review");
        };

        // Completing the old pre-write witness out of order cannot send a
        // duplicate or produce a terminal success for the newer projection.
        witness_ready.set(true);
        assert!(matches!(previous_confirm.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::Retired))));
        assert_eq!(witness_reads.get(), 1);
        assert_eq!(writes.get(), 0);
        assert!(review.matches(&target));
        assert!(matches!(review.intent(), FriendThreadIntent::Reply(text) if text == new_draft));
        assert_eq!(current_page.comments[0].text, "synthetic row 20");
        assert_eq!(current_page.comments[1].text, "synthetic row 17");
    }

    #[test]
    fn m48x_delayed_page_and_reply_do_not_follow_the_reader_to_another_post() {
        use std::{
            future::{Future, poll_fn},
            task::{Context, Poll, Waker},
        };

        for (pause_at_readback, reopen) in [(false, false), (true, true)] {
            let a = target();
            let mut b = a.clone();
            b.post_id += 1;
            b.view.reader_visit += 1;
            let mut reopened_a = a.clone();
            reopened_a.view.reader_visit += 2;
            let active = Cell::new(&a);
            let attempt = 10; // Deliberately reused across distinct visits.
            let page_released = Cell::new(false);
            let reply_released = Cell::new(false);
            let thread_reads = Cell::new(0);
            let writes = Cell::new(0);
            let witness_reads: Cell<usize> = Cell::new(0);

            let first = WirePage {
                actor: Some(a.actor),
                kind: Some(STATUS_THREAD),
                feature: Some(u64::from(a.post_id)),
                thread_id: Some(55),
                start: Some(0),
                count: Some(2),
                total: Some(3),
                comments: [17, 16]
                    .into_iter()
                    .map(|id| WireComment {
                        id: Some(id),
                        author: Some(a.actor),
                        timestamp: Some(7),
                        text: Some("synthetic page A".into()),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            let cursor = checked_page(&a, None, first.clone()).unwrap().next.unwrap();
            let mut tail = first;
            tail.start = Some(1);
            tail.comments[0].id = Some(16);
            tail.comments[1].id = Some(15);
            let completed_a = checked_page(&a, Some(&cursor), tail.clone()).unwrap();
            assert_eq!(completed_a.comments[0].id, 15);

            let mut page_a = std::pin::pin!(read_scoped(
                &a, Some(&cursor), || *active.get() == a,
                |req| {
                    assert_eq!(req.postid, Some(u64::from(a.post_id)));
                    ready(Ok(CPlayerGetPostedStatusResponse {
                        accountid: Some(model::steam_id_to_account(a.actor)),
                        postid: Some(u64::from(a.post_id)),
                        appid: Some(a.app),
                        status_text: Some("synthetic A".into()),
                        ..Default::default()
                    }))
                },
                |req| {
                    assert_eq!(req.start, Some(1));
                    thread_reads.set(thread_reads.get() + 1);
                    poll_fn(|_| {
                        if page_released.get() {
                            Poll::Ready(Ok(tail.clone()))
                        } else {
                            Poll::Pending
                        }
                    })
                },
            ));
            let offer = PreparedAction::new(
                &a, reply(), &witness(&a, Some(true), None, None, false),
            ).unwrap();
            let mut action_a = std::pin::pin!(run(
                &a, ActionPhase::Confirm(offer), || *active.get() == a,
                || {
                    let after = witness_reads.get() != 0;
                    witness_reads.set(witness_reads.get() + 1);
                    let (a, released) = (&a, &reply_released);
                    poll_fn(move |_| {
                        if !after || released.get() {
                            Poll::Ready(Ok(witness(a, Some(true), None, None, after)))
                        } else {
                            Poll::Pending
                        }
                    })
                },
                |mutation| {
                    assert!(matches!(mutation, Mutation::Reply(req)
                        if req.feature == Some(u64::from(a.post_id))));
                    writes.set(writes.get() + 1);
                    poll_fn(|_| {
                        if pause_at_readback || reply_released.get() {
                            Poll::Ready(Ok(post_ack()))
                        } else {
                            Poll::Pending
                        }
                    })
                },
            ));

            let mut cx = Context::from_waker(Waker::noop());
            assert!(page_a.as_mut().poll(&mut cx).is_pending());
            assert!(action_a.as_mut().poll(&mut cx).is_pending());
            assert_eq!(thread_reads.get(), 1);
            assert_eq!(writes.get(), 1);
            assert_eq!(witness_reads.get(), 1 + usize::from(pause_at_readback));

            // Move to B with a new draft. Only B's own read-only review
            // may carry it forward while the two previous A futures wait.
            active.set(&b);
            let mut action_b = std::pin::pin!(run(
                &b, ActionPhase::Prepare(FriendThreadIntent::Reply("new B draft".into())),
                || *active.get() == b,
                || ready(Ok(witness(&b, Some(true), None, None, false))),
                |_| { writes.set(writes.get() + 1); ready(Ok(post_ack())) },
            ));
            let Poll::Ready(Ok(ActionResult::Review(offer_b))) = action_b.as_mut().poll(&mut cx) else {
                panic!("B needs its own read-only review");
            };
            let current = if reopen { &reopened_a } else { &b };
            active.set(current);
            assert!(FriendThreadReceipt {
                owner: a.clone(), attempt, result: Ok(completed_a), confirmed_withdrawal: false,
            }.into_current(Some((current, attempt))).is_none());
            let mut reused_cursor = std::pin::pin!(read_scoped(
                current, Some(&cursor), || true,
                |_| -> std::future::Ready<_> { panic!("old cursor reached parent read"); },
                |_| -> std::future::Ready<_> { panic!("old cursor reached thread read"); },
            ));
            assert!(matches!(reused_cursor.as_mut().poll(&mut cx),
                Poll::Ready(Err(Failure::PageChanged))));
            page_released.set(true);
            reply_released.set(true);
            assert!(matches!(page_a.as_mut().poll(&mut cx), Poll::Ready(Err(Failure::Retired))));
            assert!(matches!(action_a.as_mut().poll(&mut cx), Poll::Ready(Err(Error::Retired))));
            assert_eq!(writes.get(), 1);
            assert_eq!(witness_reads.get(), 1 + usize::from(pause_at_readback));
            assert!(offer_b.matches(&b));
            assert!(!offer_b.matches(&reopened_a));
            assert!(matches!(offer_b.intent(), FriendThreadIntent::Reply(text) if text == "new B draft"));
        }
    }

    #[tokio::test]
    async fn m54s_repeat_same_literal_requires_current_comment_id_and_author() {
        let a = target();
        let mut b = a.clone();
        b.view.viewer = model::account_to_steam_id(23);
        b.view.login_generation += 1;
        b.view.reader_visit += 1;
        let text = "synthetic reply\n第二行 <b>literal</b>";
        let intent = || FriendThreadIntent::Reply(text.into());
        let rows = |rows: &[(u64, SteamId)]| {
            let count = rows.len() as i32;
            Witness::from_wire(
                &b,
                WirePage {
                    actor: Some(b.actor),
                    thread_id: Some(55),
                    start: Some(0),
                    count: Some(count),
                    total: Some(count),
                    kind: Some(STATUS_THREAD),
                    feature: Some(u64::from(b.post_id)),
                    can_post: Some(true),
                    comments: rows
                        .iter()
                        .map(|&(id, author)| WireComment {
                            id: Some(id),
                            author: Some(author),
                            timestamp: Some(7),
                            text: Some(text.into()),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
            )
            .unwrap()
        };

        for (comment_id, after, verified) in [
            (66, rows(&[(66, a.view.viewer)]), false),
            (67, rows(&[(67, a.view.viewer), (66, a.view.viewer)]), false),
            (67, rows(&[(68, b.view.viewer), (66, a.view.viewer)]), false),
            (67, rows(&[(67, b.view.viewer), (66, a.view.viewer)]), true),
        ] {
            let before = || rows(&[(66, a.view.viewer)]);
            let ActionResult::Review(offer) = run(
                &b,
                ActionPhase::Prepare(intent()),
                || true,
                || ready(Ok(before())),
                |_| -> std::future::Ready<Result<MutationReceipt, Error>> {
                    panic!("review must be read-only")
                },
            )
            .await
            .unwrap() else {
                panic!("a new account requires its own review")
            };
            assert!(offer.matches(&b));
            assert!(!offer.matches(&a));
            let writes = Cell::new(0);
            let mut reads = VecDeque::from([before(), after]);
            let result = run(
                &b,
                ActionPhase::Confirm(offer),
                || true,
                || ready(Ok(reads.pop_front().expect("never retry a write"))),
                |request| {
                    assert!(matches!(request, Mutation::Reply(req)
                        if req.text.as_deref() == Some(text)
                            && req.actor == Some(a.actor)
                            && req.feature == Some(u64::from(a.post_id))));
                    writes.set(writes.get() + 1);
                    ready(Ok(MutationReceipt::Reply(PostReply {
                        comment: Some(comment_id),
                        thread: Some(55),
                        count: Some(2),
                        upvotes: Some(0),
                    })))
                },
            )
            .await;
            if verified {
                assert!(matches!(
                    result,
                    Ok(ActionResult::Confirmed(FriendThreadActionEffect::ReplyPosted {
                        comment_id: 67,
                        total: 2,
                    }))
                ));
            } else {
                assert!(matches!(result, Err(Error::Unverified)));
            }
            assert_eq!(writes.get(), 1);
            assert_eq!(reads.len(), usize::from(comment_id == 66));
        }
    }

    #[test]
    fn m54s_verified_old_readback_is_retired_after_account_aba() {
        use std::{
            future::{Future, poll_fn},
            task::{Context, Poll, Waker},
        };

        let a = target();
        let mut b = a.clone();
        b.view.viewer = model::account_to_steam_id(23);
        b.view.login_generation += 1;
        let mut returned = a.clone();
        returned.view.login_generation += 2;
        // Keep the exact post/thread and even reuse the reader_visit. A new
        // login generation alone must retire the in-flight old account work.
        let active = Cell::new(&a);
        let release = Cell::new(false);
        let reads = Cell::new(0);
        let writes = Cell::new(0);
        let before = witness(&a, Some(true), None, None, false);
        let offer = PreparedAction::new(&a, reply(), &before).unwrap();
        let mut old = std::pin::pin!(run(
            &a,
            ActionPhase::Confirm(offer),
            || *active.get() == a,
            || {
                let n = reads.get() + 1;
                reads.set(n);
                let (a, release) = (&a, &release);
                poll_fn(move |_| match n {
                    1 => Poll::Ready(Ok(witness(a, Some(true), None, None, false))),
                    2 if release.get() => {
                        Poll::Ready(Ok(witness(a, Some(true), None, None, true)))
                    }
                    2 => Poll::Pending,
                    _ => panic!("never retry a write"),
                })
            },
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(post_ack()))
            },
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(old.as_mut().poll(&mut cx).is_pending());
        assert_eq!((writes.get(), reads.get()), (1, 2));

        active.set(&b);
        let mut review = std::pin::pin!(run(
            &b,
            ActionPhase::Prepare(reply()),
            || *active.get() == b,
            || ready(Ok(witness(&b, Some(true), None, None, false))),
            |_| -> std::future::Ready<Result<MutationReceipt, Error>> {
                panic!("review must be read-only")
            },
        ));
        let Poll::Ready(Ok(ActionResult::Review(offer_b))) = review.as_mut().poll(&mut cx) else {
            panic!("same literal needs a fresh review in the new account")
        };
        assert!(offer_b.matches(&b));
        assert!(!offer_b.matches(&returned));

        active.set(&returned);
        release.set(true);
        assert!(matches!(
            old.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::Retired))
        ));
        assert_eq!((writes.get(), reads.get()), (1, 2));
    }
}
