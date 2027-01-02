//! One explicit, process-local Manual video segment; not a setting or a new capture permission.
use super::system::recording::RecordingScope;
use std::time::Instant;

#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub(crate) enum Phase {
    Start { segment:u64 },
    Stop { segment:u64, attempt:u64 },
}

#[derive(Clone,Copy,Debug,Eq,PartialEq)]
enum Stage {
    Waiting,
    Dispatching,
    Started { attempt:u64 },
    Stopping { attempt:u64, edge:Instant },
}
struct Segment {
    scope:RecordingScope,
    serial:u64,
    // The arm time until Start is spent; then the accepted Start edge. Two
    // separately authenticated producer stamps may have the same clock tick.
    edge_not_before:Instant,
    expires:Instant,
    // A transient pre-stop refusal consumes its producer edge. A later
    // independently stamped press must be strictly newer than that refusal.
    stop_retry_after:Option<Instant>,
    stage:Stage,
}
#[derive(Default)]
pub(crate) struct ManualClipKey {
    serial:u64,
    current:Option<Segment>,
}
impl ManualClipKey {
    pub(crate) fn arm(&mut self,scope:RecordingScope,now:Instant,expires:Instant)->bool {
        if self.current.is_some() || now>=expires || !scope.valid(){return false;}
        let Some(serial)=self.serial.checked_add(1)else{return false;};
        self.serial=serial;
        self.current=Some(Segment{scope,serial,edge_not_before:now,expires,stop_retry_after:None,stage:Stage::Waiting});
        true
    }
    pub(crate) fn waiting(&self)->bool {
        self.current.as_ref().is_some_and(|s|s.stage==Stage::Waiting)
    }
    pub(crate) fn expire(&mut self,now:Instant)->bool {
        if self.current.as_ref().is_some_and(|s|s.stage==Stage::Waiting && now>=s.expires){
            self.retire();true
        }else{false}
    }
    pub(crate) fn retire(&mut self){self.current=None;}
    pub(crate) fn retire_wrong_scope(&mut self,scope:&RecordingScope){
        if self.current.as_ref().is_some_and(|s|&s.scope!=scope){self.retire();}
    }
    pub(crate) fn attempt(&self,scope:&RecordingScope)->Option<u64>{
        let s=self.current.as_ref().filter(|s|&s.scope==scope)?;
        if let Stage::Started{attempt}=s.stage{Some(attempt)}else{None}
    }
    pub(crate) fn phase(&self,scope:&RecordingScope,now:Instant,start_ready:bool,ready_attempt:Option<u64>)->Option<Phase>{
        let s=self.current.as_ref().filter(|s|&s.scope==scope)?;
        match s.stage {
            Stage::Waiting if start_ready && now<s.expires && now>=s.edge_not_before =>
                Some(Phase::Start{segment:s.serial}),
            Stage::Started{attempt} if ready_attempt==Some(attempt) =>
                Some(Phase::Stop{segment:s.serial,attempt}),
            _=>None,
        }
    }
    /// Spend before starting/stopping. Only the matching result can advance
    /// Dispatching to Started. A refusal never becomes another start gesture.
    pub(crate) fn spend(&mut self,scope:&RecordingScope,phase:Phase,queued_at:Instant,now:Instant,
        start_ready:bool,ready_attempt:Option<u64>)->bool {
        if self.phase(scope,now,start_ready,ready_attempt)!=Some(phase){return false;}
        let Some(s)=self.current.as_mut()else{return false;};
        if queued_at<s.edge_not_before || queued_at>now {return false;}
        match phase {
            Phase::Start{..} => {
                if queued_at>=s.expires{return false;}
                s.edge_not_before=queued_at;
                s.stage=Stage::Dispatching;
            }
            Phase::Stop{attempt,..} => {
                if s.stop_retry_after.is_some_and(|after|queued_at<=after){return false;}
                s.stage=Stage::Stopping{attempt,edge:queued_at};
            },
        }
        true
    }
    pub(crate) fn start_result(&mut self,scope:&RecordingScope,segment:u64,attempt:Option<u64>){
        let Some(s)=self.current.as_mut().filter(|s|&s.scope==scope&&s.serial==segment&&s.stage==Stage::Dispatching)else{return;};
        if let Some(attempt)=attempt.filter(|a|*a!=0){s.stage=Stage::Started{attempt};}
        else{self.retire();}
    }
    /// Only a typed still-current, pre-stop WouldBlock can preserve this
    /// exact segment. The next queue publication still requires a healthy
    /// readback and fresh edge; never queue, extend the lease or retry here.
    pub(crate) fn stop_busy(&mut self,scope:&RecordingScope,phase:Phase,queued_at:Instant,now:Instant)->bool {
        let Phase::Stop{segment,attempt}=phase else{return false;};
        let Some(s)=self.current.as_mut().filter(|s| &s.scope==scope && s.serial==segment) else{return false;};
        // Busy can precede spend. After spend it must belong to that Stop's
        // exact admitted producer edge, not another producer or retry.
        match s.stage {
            Stage::Started{attempt:a} if a==attempt => {},
            Stage::Stopping{attempt:a,edge} if a==attempt && edge==queued_at => {},
            _=>return false,
        }
        if queued_at<s.edge_not_before || queued_at>now || s.stop_retry_after.is_some_and(|after|queued_at<=after){
            return false;
        }
        s.stop_retry_after=Some(now);
        s.stage=Stage::Started{attempt};
        true
    }
    pub(crate) fn retire_phase(&mut self,scope:&RecordingScope,phase:Phase){
        // A delayed rejected packet cannot erase a replacement segment.
        if self.current.as_ref().is_some_and(|s| &s.scope==scope && match phase{
            Phase::Start{segment}=>s.serial==segment && s.stage==Stage::Waiting,
            Phase::Stop{segment,attempt}=>s.serial==segment && matches!(s.stage,
                Stage::Started{attempt:a}|Stage::Stopping{attempt:a,..} if a==attempt),
        }){self.retire();}
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::time::Duration;
    fn scope()->RecordingScope{RecordingScope{account:1,app_id:2,session:3,output:"synthetic".into()}}
    #[test]
    fn w52_manual_clip_key_exact_start_and_stop_once_after_first_frame(){
        let s=scope();let now=Instant::now();let deadline=now+Duration::from_secs(20);
        let mut key=ManualClipKey::default();
        assert!(key.phase(&s,now,true,None).is_none());
        assert!(key.arm(s.clone(),now,deadline));assert!(!key.arm(s.clone(),now,deadline));
        let start=key.phase(&s,now,true,None).unwrap();
        assert!(!key.spend(&s,start,now-Duration::from_millis(1),now,true,None));
        assert!(key.spend(&s,start,now,now,true,None));
        assert!(!key.spend(&s,start,now,now,true,None));
        assert!(key.phase(&s,now,true,None).is_none());
        let Phase::Start{segment}=start else{panic!()};
        key.start_result(&s,segment,Some(41));
        assert_eq!(key.attempt(&s),Some(41));
        assert!(key.phase(&s,now,false,None).is_none()); // before real first frame
        assert!(key.phase(&s,now,false,Some(42)).is_none());
        let stop=key.phase(&s,deadline,false,Some(41)).unwrap(); // active lease, not a new 20s start
        assert_eq!(stop,Phase::Stop{segment,attempt:41});
        assert!(!key.spend(&s,start,now,deadline,false,Some(41)));
        assert!(key.spend(&s,stop,deadline,deadline,false,Some(41)));
        assert!(!key.spend(&s,stop,deadline,deadline,false,Some(41)));
        assert!(key.phase(&s,deadline,true,None).is_none());
        key.retire_phase(&s,stop); // actual terminal stop result, never Busy
        assert!(key.attempt(&s).is_none());
    }
    #[test]
    fn w52_manual_stop_busy_rejects_old_edge_before_and_after_spend(){
        let s=scope();let now=Instant::now();let mut key=ManualClipKey::default();
        assert!(key.arm(s.clone(),now,now+Duration::from_secs(20)));
        let start=key.phase(&s,now,true,None).unwrap();
        assert!(key.spend(&s,start,now,now,true,None));
        let Phase::Start{segment}=start else{panic!()};
        key.start_result(&s,segment,Some(41));
        let first=now+Duration::from_millis(100);
        let stop=key.phase(&s,first,false,Some(41)).unwrap();
        assert!(key.stop_busy(&s,stop,first,first)); // first readback, no spend
        assert!(key.phase(&s,first,false,None).is_none()); // no healthy readback yet
        assert!(!key.spend(&s,stop,first,first,false,Some(41)));
        let second=first+Duration::from_millis(100);
        assert!(key.spend(&s,stop,second,second,false,Some(41)));
        assert!(key.phase(&s,second,false,Some(41)).is_none()); // spent: pending final gate
        assert!(key.stop_busy(&s,stop,second,second)); // second readback, before actual stop
        assert!(!key.stop_busy(&s,stop,second,second)); // same edge never rearmed
        assert!(!key.spend(&s,stop,second,second,false,Some(41)));
        let third=second+Duration::from_millis(100);
        assert!(key.phase(&s,third,false,Some(42)).is_none());
        let other=RecordingScope{output:"other".into(),..s.clone()};
        assert!(!key.stop_busy(&other,stop,third,third));
        assert!(key.spend(&s,stop,third,third,false,Some(41)));
        key.retire_phase(&s,stop);
        assert!(!key.stop_busy(&s,stop,third,third));
        assert!(key.phase(&s,third,false,Some(41)).is_none());
    }
    #[test]
    fn w53_manual_clip_key_game_switch_retires_old_start_and_stop() {
        let game_a = scope();
        let game_b = RecordingScope { app_id: game_a.app_id + 1, ..game_a.clone() };
        let relaunched_a = RecordingScope { session: game_a.session + 1, ..game_a.clone() };
        let now = Instant::now();
        let later = now + Duration::from_millis(300);
        let expiry = now + Duration::from_secs(20);
        let mut key = ManualClipKey::default();

        assert!(key.arm(game_a.clone(), now, expiry));
        let old_start = key.phase(&game_a, now, true, None).unwrap();
        let Phase::Start { segment } = old_start else { panic!() };
        assert!(key.spend(&game_a, old_start, now, now, true, None));
        key.start_result(&game_a, segment, Some(41));
        let old_stop = key.phase(&game_a, later, false, Some(41)).unwrap();

        key.retire_wrong_scope(&game_b);
        assert!(key.phase(&game_b, later, true, Some(41)).is_none());
        key.retire_wrong_scope(&relaunched_a);
        assert!(key.phase(&relaunched_a, later, true, Some(41)).is_none());
        assert!(key.arm(relaunched_a.clone(), later, expiry));
        let fresh_start = key.phase(&relaunched_a, later, true, None).unwrap();
        assert_ne!(old_start, fresh_start);
        assert!(!key.spend(&relaunched_a, old_start, now, later, true, None));
        assert!(!key.spend(&relaunched_a, old_stop, later, later, false, Some(41)));
        key.start_result(&game_a, segment, Some(41));
        key.retire_phase(&game_a, old_stop);
        assert!(key.spend(&relaunched_a, fresh_start, later, later, true, None));
    }

    #[test]
    fn w52_manual_clip_key_expiry_refusal_scope_and_replacement_do_not_rearm(){
        let s=scope();let now=Instant::now();let expires=now+Duration::from_secs(20);
        let mut key=ManualClipKey::default();
        assert!(key.arm(s.clone(),now,expires));
        let start=key.phase(&s,now,true,None).unwrap();
        assert!(!key.spend(&s,start,now,expires,true,None));
        assert!(key.expire(expires));
        assert!(key.arm(s.clone(),expires,expires+Duration::from_secs(20)));
        let next=key.phase(&s,expires,true,None).unwrap();
        assert_ne!(next,start);key.retire_phase(&s,start);
        assert_eq!(key.phase(&s,expires,true,None),Some(next));
        assert!(key.spend(&s,next,expires,expires,true,None));
        let Phase::Start{segment}=next else{panic!()};key.start_result(&s,segment,None);
        assert!(key.phase(&s,expires,true,None).is_none());
        assert!(key.arm(s.clone(),expires,expires+Duration::from_secs(20)));
        let mut other=s.clone();other.output="replacement".into();
        assert!(key.phase(&other,expires,true,None).is_none());
        key.retire_wrong_scope(&other);assert!(key.phase(&s,expires,true,None).is_none());
    }

    #[test]
    fn m42m_manual_clip_stop_rejects_edge_which_predates_accepted_start() {
        let s = scope();
        let t = Instant::now();
        let early = t + Duration::from_millis(10);
        let started = t + Duration::from_millis(20);
        let ready = t + Duration::from_millis(60);
        let mut key = ManualClipKey::default();
        assert!(key.arm(s.clone(), t, t + Duration::from_secs(20)));
        let start = key.phase(&s, started, true, None).unwrap();
        assert!(key.spend(&s, start, started, started, true, None));
        let Phase::Start { segment } = start else { panic!() };
        key.start_result(&s, segment, Some(7));
        let stop = key.phase(&s, ready, false, Some(7)).unwrap();

        assert!(!key.spend(&s, stop, early, ready, false, Some(7)));
        assert!(!key.stop_busy(&s, stop, early, ready));
        assert_eq!(key.phase(&s, ready, false, Some(7)), Some(stop));
        assert!(key.spend(&s, stop, ready, ready, false, Some(7)));
        key.retire_phase(&s, stop);
        assert!(key.phase(&s, ready, false, Some(7)).is_none());
    }

    #[test]
    fn m42m_manual_clip_busy_must_match_the_exact_spent_stop_edge() {
        let s = scope();
        let t = Instant::now();
        let t1 = t + Duration::from_millis(10);
        let t2 = t + Duration::from_millis(20);
        let t3 = t + Duration::from_millis(30);
        let t4 = t + Duration::from_millis(40);
        let mut key = ManualClipKey::default();
        assert!(key.arm(s.clone(), t, t + Duration::from_secs(20)));
        let start = key.phase(&s, t, true, None).unwrap();
        assert!(key.spend(&s, start, t, t, true, None));
        let Phase::Start { segment } = start else { panic!() };
        key.start_result(&s, segment, Some(7));
        let stop = key.phase(&s, t2, false, Some(7)).unwrap();
        assert!(key.spend(&s, stop, t2, t2, false, Some(7)));

        assert!(!key.stop_busy(&s, stop, t1, t3)); // earlier producer
        assert!(!key.stop_busy(&s, stop, t3, t3)); // different producer, not spent
        assert!(key.phase(&s, t3, false, Some(7)).is_none());
        assert!(key.stop_busy(&s, stop, t2, t3)); // precise typed pre-stop Busy
        assert!(!key.stop_busy(&s, stop, t2, t3)); // duplicate result
        assert!(!key.spend(&s, stop, t3, t3, false, Some(7))); // captured before retry was published
        assert!(key.spend(&s, stop, t4, t4, false, Some(7))); // independent fresh press
        key.retire_phase(&s, stop);
        assert!(key.phase(&s, t4, false, Some(7)).is_none());
    }

    #[test]
    fn m43v_manual_registered_key_and_guard_share_one_phase_without_recent_fallback() {
        use super::super::{ReplayQueueIntent, ReplayQueueOwner, ReplayQueueTarget,
            quick_access::chord_bridge::ReplayGuardHold};

        let now = Instant::now();
        let game = ReplayQueueTarget {
            scope: scope(), launch_epoch: 4, login_generation: 5, game_instance: 6,
        };
        for keyboard_first in [false, true] {
            let mut key = ManualClipKey::default();
            let mut queue = ReplayQueueOwner::default();
            let mut guard = ReplayGuardHold::default();
            assert!(key.arm(game.scope.clone(), now, now + Duration::from_secs(20)));
            let start = key.phase(&game.scope, now, true, None).unwrap();
            queue.publish_intent(Some(game.clone()), ReplayQueueIntent::Manual(start));

            let publication = queue.guard_publication().unwrap();
            assert!(queue.stamp_registered_key(publication, false, now).is_none());
            guard.taking(Some(publication));
            let capture_key = |q: &mut ReplayQueueOwner| {
                q.stamp_registered_key(publication, true, now).unwrap()
            };
            let capture_pad = |q: &mut ReplayQueueOwner, h: &mut ReplayGuardHold| {
                q.stamp_guard_hold(h.take(true).unwrap(), now).unwrap()
            };
            let (winner, duplicate) = if keyboard_first {
                (capture_key(&mut queue), capture_pad(&mut queue, &mut guard))
            } else {
                (capture_pad(&mut queue, &mut guard), capture_key(&mut queue))
            };
            assert!(queue.admit(&winner, Some(&game), now));
            assert!(queue.guard_publication().is_none());
            assert!(!queue.admit(&duplicate, Some(&game), now + Duration::from_millis(250)));
            assert!(guard.take(true).is_none());
            assert!(key.spend(&game.scope, start, now, now, true, None));
            let Phase::Start { segment } = start else { panic!() };
            key.start_result(&game.scope, segment, Some(41));
            let t = now + Duration::from_millis(250);
            assert!(key.phase(&game.scope, t, false, None).is_none());

            let stop = key.phase(&game.scope, t, false, Some(41)).unwrap();
            queue.publish_intent(Some(game.clone()), ReplayQueueIntent::Manual(stop));
            assert!(!queue.admit(&duplicate, Some(&game), t));
            assert!(queue.stamp_registered_key(publication, true, t).is_none());
            let stop_publication = queue.guard_publication().unwrap();
            assert!(queue.stamp_registered_key(stop_publication, false, t).is_none());
            let fresh = queue.stamp_registered_key(stop_publication, true, t).unwrap();
            assert!(queue.admit(&fresh, Some(&game), t));
            assert!(key.spend(&game.scope, stop, t, t, false, Some(41)));
            key.retire_phase(&game.scope, stop);
            assert!(key.phase(&game.scope, t, true, Some(41)).is_none());
        }
    }

    #[test]
    fn m43v_manual_down_before_cover_cannot_use_reopened_or_changed_foreground() {
        use super::super::{ReplayQueueIntent, ReplayQueueOwner, ReplayQueueTarget,
            quick_access::chord_bridge::ReplayGuardHold, recording_batch_entry_allowed};

        let now = Instant::now();
        let t = now + Duration::from_millis(250);
        let a = ReplayQueueTarget {
            scope: scope(), launch_epoch: 4, login_generation: 5, game_instance: 6,
        };
        let b = ReplayQueueTarget {
            scope: RecordingScope { app_id: a.scope.app_id + 1, ..a.scope.clone() },
            game_instance: a.game_instance + 1,
            ..a.clone()
        };
        for show_other_game in [false, true] {
            let mut key = ManualClipKey::default();
            let mut queue = ReplayQueueOwner::default();
            let mut guard = ReplayGuardHold::default();
            let expiry = now + Duration::from_secs(20);
            assert!(key.arm(a.scope.clone(), now, expiry));
            let start = key.phase(&a.scope, now, true, None).unwrap();
            queue.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(start));
            let original = queue.guard_publication().unwrap();
            guard.taking(Some(original));
            let delayed_key = queue.stamp_registered_key(original, true, now).unwrap();

            // Same uncovered sample can contain a QAM/OSK opener. The opener
            // wins the entire drain before any recording action is admitted.
            assert!(!recording_batch_entry_allowed(true, true, false));
            queue.publish(None);
            key.retire();
            assert!(key.phase(&a.scope, t, true, None).is_none());
            if show_other_game {
                queue.publish(Some(b.clone())); // Different authorized Background owner.
                let recent = queue.guard_publication().unwrap();
                assert!(!queue.admit(&delayed_key, Some(&b), t));
                assert!(queue.stamp_registered_key(recent, true, t).is_none());
            }
            assert!(key.arm(a.scope.clone(), t, expiry)); // Fresh explicit approval on return.
            let next = key.phase(&a.scope, t, true, None).unwrap();
            assert_ne!(start, next);
            queue.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(next));
            assert!(!queue.admit(&delayed_key, Some(&a), t));
            assert!(queue.stamp_registered_key(original, true, t).is_none());
            let release = guard.take(true).unwrap();
            assert!(queue.stamp_guard_hold(release, t).is_none());
            assert!(guard.take(true).is_none());

            guard.taking(queue.guard_publication()); // New physical hold under the current owner.
            let fresh = queue.stamp_guard_hold(guard.take(true).unwrap(), t).unwrap();
            assert!(recording_batch_entry_allowed(true, false, false));
            assert!(queue.admit(&fresh, Some(&a), t));
            assert!(key.spend(&a.scope, next, t, t, true, None));
        }
    }


    #[test]
    fn m46c_manual_stop_release_cannot_cross_pause_into_recent_or_rearmed_manual() {
        use super::super::{ReplayQueueIntent, ReplayQueueOwner, ReplayQueueTarget,
            quick_access::chord_bridge::ReplayGuardHold, recording_batch_entry_allowed};

        let started = Instant::now();
        let stop_at = started + Duration::from_millis(200);
        let resumed = started + Duration::from_millis(400);
        let expires = started + Duration::from_secs(20);
        let original = ReplayQueueTarget {
            scope: scope(), launch_epoch: 4, login_generation: 5, game_instance: 6,
        };
        let other = ReplayQueueTarget {
            scope: RecordingScope { app_id: original.scope.app_id + 1, ..original.scope.clone() },
            game_instance: original.game_instance + 1,
            ..original.clone()
        };

        for next in [&original, &other] {
            let mut key = ManualClipKey::default();
            let mut queue = ReplayQueueOwner::default();
            let mut held = ReplayGuardHold::default();
            assert!(key.arm(original.scope.clone(), started, expires));
            let start = key.phase(&original.scope, started, true, None).unwrap();
            queue.publish_intent(Some(original.clone()), ReplayQueueIntent::Manual(start));
            let pub_start = queue.guard_publication().unwrap();
            let initial = queue.stamp_registered_key(pub_start, true, started).unwrap();
            assert!(queue.admit(&initial, Some(&original), started));
            assert!(key.spend(&original.scope, start, started, started, true, None));
            let Phase::Start { segment } = start else { panic!() };
            key.start_result(&original.scope, segment, Some(41));

            let stop = key.phase(&original.scope, stop_at, false, Some(41)).unwrap();
            queue.publish_intent(Some(original.clone()), ReplayQueueIntent::Manual(stop));
            let pub_stop = queue.guard_publication().unwrap();
            held.taking(Some(pub_stop));
            let old_stop = queue.stamp_registered_key(pub_stop, true, stop_at).unwrap();

            // The real inactive fence unpublishes the queue and revokes Manual.
            assert!(!recording_batch_entry_allowed(false, false, false));
            queue.publish(None);
            key.retire();
            assert!(queue.guard_publication().is_none());
            assert!(key.phase(&original.scope, stop_at, false, Some(41)).is_none());

            assert!(recording_batch_entry_allowed(true, false, false));
            queue.publish(Some(next.clone()));
            let pub_recent = queue.guard_publication().unwrap();
            assert_ne!(pub_stop, pub_recent);
            assert!(!queue.admit(&old_stop, Some(next), resumed));
            assert!(queue.stamp_registered_key(pub_stop, true, resumed).is_none());
            assert!(queue.stamp_guard_hold(held.take(true).unwrap(), resumed).is_none());
            assert!(held.take(true).is_none());
            assert!(queue.stamp_registered_key(pub_recent, true, resumed).is_none());
            let recent = queue.stamp_registered_key(pub_recent, false, resumed).unwrap();
            let recent_bounce = queue.stamp_registered_key(pub_recent, false, resumed).unwrap();
            assert!(!recent.is_manual());
            assert!(queue.admit(&recent, Some(next), resumed));
            assert!(!queue.admit(&recent_bounce, Some(next), resumed));
            assert!(key.phase(&next.scope, resumed, true, None).is_none());

            // Only a fresh, explicitly armed Manual phase may start.
            assert!(key.arm(next.scope.clone(), resumed, expires));
            let fresh = key.phase(&next.scope, resumed, true, None).unwrap();
            assert_ne!(start, fresh);
            queue.publish_intent(Some(next.clone()), ReplayQueueIntent::Manual(fresh));
            let pub_fresh = queue.guard_publication().unwrap();
            assert!(!queue.admit(&old_stop, Some(next), resumed));
            assert!(!queue.admit(&recent_bounce, Some(next), resumed));
            assert!(queue.stamp_registered_key(pub_fresh, false, resumed).is_none());
            assert!(!key.spend(&next.scope, stop, stop_at, resumed, true, None));
            key.retire_phase(&original.scope, stop);
            assert_eq!(key.phase(&next.scope, resumed, true, None), Some(fresh));
            let fresh_key = queue.stamp_registered_key(pub_fresh, true, resumed).unwrap();
            assert!(fresh_key.is_manual());
            assert!(queue.admit(&fresh_key, Some(next), resumed));
            assert!(key.spend(&next.scope, fresh, resumed, resumed, true, None));
            assert!(!queue.admit(&fresh_key, Some(next), resumed));
        }
    }


    #[test]
    fn m56d_clip_busy_disconnect_stop_switch_late_receipt_and_fresh_hold() {
        use super::super::{ReplayQueueIntent, ReplayQueueOwner, ReplayQueueTarget,
            quick_access::chord_bridge::ReplayGuardHold, recording_batch_entry_allowed};

        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let expires = t0 + Duration::from_secs(20);
        let a = ReplayQueueTarget {
            scope: scope(), launch_epoch: 4, login_generation: 5, game_instance: 6,
        };
        let b = ReplayQueueTarget {
            scope: RecordingScope { app_id: a.scope.app_id + 1, session: a.scope.session + 1, ..a.scope.clone() },
            launch_epoch: a.launch_epoch + 1, game_instance: a.game_instance + 1, ..a.clone()
        };
        let mut key = ManualClipKey::default();
        let mut q = ReplayQueueOwner::default();
        let mut hold = ReplayGuardHold::default();

        assert!(key.arm(a.scope.clone(), t0, expires));
        let start_a = key.phase(&a.scope, t0, true, None).unwrap();
        q.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(start_a));
        let first = q.guard_publication().unwrap();
        hold.taking(Some(first));
        let pad = q.stamp_guard_hold(hold.take(true).unwrap(), t0).unwrap();
        let echo = q.stamp_registered_key(first, true, t0).unwrap();
        assert!(q.admit(&pad, Some(&a), t0));
        assert!(key.spend(&a.scope, start_a, pad.queued_at, t0, true, None));
        assert!(!q.admit(&echo, Some(&a), t0));
        let Phase::Start { segment: seg_a } = start_a else { panic!() };
        key.start_result(&a.scope, seg_a, Some(41));
        let stop_a = key.phase(&a.scope, at(200), false, Some(41)).unwrap();
        q.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(stop_a));
        let pub_stop = q.guard_publication().unwrap();

        // A typed pre-stop Busy consumed the old producer. A disconnected hold
        // already begun on this same lease must not be donated when healthy.
        hold.taking(Some(pub_stop));
        let busy = q.stamp_registered_key(pub_stop, true, at(200)).unwrap();
        assert!(q.admit(&busy, Some(&a), at(200)));
        assert!(key.stop_busy(&a.scope, stop_a, busy.queued_at, at(200)));
        assert_eq!(key.phase(&a.scope, at(201), false, None), None);
        assert!(q.guard_publication().is_none());
        assert!(hold.take(false).is_none());
        q.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(stop_a));
        assert_ne!(q.guard_publication(), Some(pub_stop));
        assert!(hold.take(true).is_none());
        assert!(!q.admit(&busy, Some(&a), at(400)));
        assert!(q.stamp_registered_key(pub_stop, true, at(400)).is_none());
        assert!(!key.spend(&a.scope, stop_a, at(200), at(400), false, Some(41)));

        hold.taking(q.guard_publication());
        let pub_retry = q.guard_publication().unwrap();
        let retry = q.stamp_guard_hold(hold.take(true).unwrap(), at(400)).unwrap();
        let retry_echo = q.stamp_registered_key(pub_retry, true, at(400)).unwrap();
        assert!(q.admit(&retry, Some(&a), at(400)));
        assert!(key.spend(&a.scope, stop_a, retry.queued_at, at(400), false, Some(41)));
        assert!(!q.admit(&retry_echo, Some(&a), at(400)));
        assert_eq!(key.phase(&a.scope, at(600), false, Some(41)), None);
        assert!(!key.spend(&a.scope, stop_a, at(600), at(600), false, Some(41)));
        let while_stopping = key.phase(&a.scope, at(600), false, Some(41));
        // Same production publication choice: no Manual phase while stopping.
        if let Some(phase) = while_stopping {
            q.publish_intent(Some(a.clone()), ReplayQueueIntent::Manual(phase));
        } else {
            q.publish(None);
        }
        assert!(q.guard_publication().is_none());
        hold.taking(q.guard_publication());

        // Foreground replacement while Stop is outstanding, including a
        // reused numeric attempt on the next app. No cross-game readback.
        assert!(!recording_batch_entry_allowed(false, false, false));
        q.publish(None);
        key.retire_wrong_scope(&b.scope);
        q.publish(Some(b.clone()));
        assert!(hold.take(true).is_none());
        assert!(!q.admit(&retry_echo, Some(&b), at(700)));
        assert!(!q.admit(&retry, Some(&b), at(700)));
        // A fresh background gesture may save B's recent clip only once.
        // Neither the old Manual chord nor this Background stamp can become
        // a permission for the next explicitly armed Manual segment.
        hold.taking(q.guard_publication());
        let pub_b = q.guard_publication().unwrap();
        let recent = q.stamp_guard_hold(hold.take(true).unwrap(), at(700)).unwrap();
        let recent_echo = q.stamp_registered_key(pub_b, false, at(700)).unwrap();
        assert!(!recent.is_manual());
        assert!(q.admit(&recent, Some(&b), at(700)));
        assert!(!q.admit(&recent_echo, Some(&b), at(700)));
        assert!(key.phase(&b.scope, at(700), true, None).is_none());
        assert!(key.arm(b.scope.clone(), at(700), expires));
        let start_b = key.phase(&b.scope, at(700), true, None).unwrap();
        q.publish_intent(Some(b.clone()), ReplayQueueIntent::Manual(start_b));
        assert!(q.stamp_registered_key(pub_retry, true, at(700)).is_none());
        assert!(!q.admit(&recent_echo, Some(&b), at(700)));
        hold.taking(q.guard_publication());
        let fresh = q.stamp_guard_hold(hold.take(true).unwrap(), at(700)).unwrap();
        assert!(recording_batch_entry_allowed(true, false, false));
        assert!(q.admit(&fresh, Some(&b), at(700)));
        assert!(key.spend(&b.scope, start_b, fresh.queued_at, at(700), true, None));
        let Phase::Start { segment: seg_b } = start_b else { panic!() };
        assert_ne!(seg_a, seg_b);
        key.start_result(&b.scope, seg_b, Some(41));
        assert!(!key.stop_busy(&a.scope, stop_a, retry.queued_at, at(700)));
        key.retire_phase(&a.scope, stop_a);
        key.start_result(&a.scope, seg_a, Some(41));
        let stop_b = key.phase(&b.scope, at(900), false, Some(41)).unwrap();
        assert_ne!(stop_a, stop_b);
        q.publish_intent(Some(b.clone()), ReplayQueueIntent::Manual(stop_b));
        hold.taking(q.guard_publication());
        let fresh_stop = q.stamp_guard_hold(hold.take(true).unwrap(), at(900)).unwrap();
        assert!(q.admit(&fresh_stop, Some(&b), at(900)));
        assert!(key.spend(&b.scope, stop_b, fresh_stop.queued_at, at(900), false, Some(41)));
        key.retire_phase(&b.scope, stop_b);
        assert_eq!(key.phase(&b.scope, at(900), true, Some(41)), None);
    }

}
