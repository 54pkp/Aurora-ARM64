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
}
struct Segment {
    scope:RecordingScope,
    serial:u64,
    armed_at:Instant,
    expires:Instant,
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
        self.current=Some(Segment{scope,serial,armed_at:now,expires,stage:Stage::Waiting});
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
            Stage::Waiting if start_ready && now<s.expires && now>=s.armed_at =>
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
        if queued_at<s.armed_at || queued_at>now {return false;}
        match phase {
            Phase::Start{..} => {
                if queued_at>=s.expires{return false;}
                s.stage=Stage::Dispatching;
            }
            Phase::Stop{..} => self.retire(),
        }
        true
    }
    pub(crate) fn start_result(&mut self,scope:&RecordingScope,segment:u64,attempt:Option<u64>){
        let Some(s)=self.current.as_mut().filter(|s|&s.scope==scope&&s.serial==segment&&s.stage==Stage::Dispatching)else{return;};
        if let Some(attempt)=attempt.filter(|a|*a!=0){s.stage=Stage::Started{attempt};}
        else{self.retire();}
    }
    pub(crate) fn retire_phase(&mut self,scope:&RecordingScope,phase:Phase){
        // A delayed rejected packet cannot erase a replacement segment.
        if self.current.as_ref().is_some_and(|s| &s.scope==scope && match phase{
            Phase::Start{segment}=>s.serial==segment && s.stage==Stage::Waiting,
            Phase::Stop{segment,attempt}=>s.serial==segment && s.stage==(Stage::Started{attempt}),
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
}
