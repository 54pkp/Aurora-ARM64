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
}
