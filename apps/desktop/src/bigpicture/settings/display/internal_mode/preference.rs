//! Private explicit receipt; no startup reader or auto-apply path.
use super::*;
use serde::{Deserialize,Serialize};
use std::io::{self,Read};

const BASENAME:&str="internal_resolution.json";
const LIMIT:u64=4096;

#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    version:u8,
    output:[u8;32],
    choice:ModeChoice,
    confirmed:Mode,
    rotation:String,
}
// A dispatch/preview/timeout/cancel is not save authority. This is a new
// terminal generation, exact same output and target, only after explicit A.
pub(super) fn confirmed(r:&ReviewUi,s:&Readback)->Option<Receipt> {
    if r.decision!=Some(true) || r.preview_frame.is_none() || r.generation==0 || r.ticket==0
        || s.ticket!=Some(r.ticket) || s.generation==0 || s.generation==r.generation
        || s.phase!=Phase::Confirmed || s.remaining_ms!=0 || !s.ready()
        || s.identity!=Some(r.identity) || s.rotation!=r.rotation
        || s.current!=Some(r.target) || s.choice!=Some(r.choice)
        || s.target_for(r.choice)!=Some(r.target) {return None;}
    Some(Receipt{version:1,output:r.identity,choice:r.choice,confirmed:r.target,rotation:r.rotation.into()})
}

fn read(path:&std::path::Path)->io::Result<Option<Receipt>> {
    let meta=match std::fs::symlink_metadata(path) {
        Ok(m)=>m,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e),
    };
    if !meta.is_file() || meta.len()>LIMIT {return Err(io::ErrorKind::InvalidData.into());}
    let mut options=std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;options.custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK);}
    let file=options.open(path)?;
    if !file.metadata()?.is_file(){return Err(io::ErrorKind::InvalidData.into());}
    let mut bytes=Vec::new();file.take(LIMIT+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64>LIMIT {return Err(io::ErrorKind::InvalidData.into());}
    serde_json::from_slice::<Receipt>(&bytes).map(Some).map_err(|_|io::ErrorKind::InvalidData.into())
}

fn persist_with(record:&Receipt, mut read:impl FnMut()->io::Result<Option<Receipt>>,
    write:impl FnOnce(&Receipt)->io::Result<()>)->io::Result<()> {
    let before=read()?;
    if before.as_ref()==Some(record){return Ok(());}
    if read()?!=before{return Err(io::ErrorKind::WouldBlock.into());}
    write(record)?;
    if read()?.as_ref()!=Some(record){return Err(io::ErrorKind::InvalidData.into());}
    Ok(())
}

pub(super) fn persist(record:&Receipt,current:impl Fn()->bool)->io::Result<()> {
    if !current(){return Err(io::ErrorKind::WouldBlock.into());}
    static SERIAL:std::sync::Mutex<()>=std::sync::Mutex::new(());
    let _serial=SERIAL.lock().map_err(|_|io::Error::other("internal preference lock unavailable"))?;
    let path=client::store::config_dir().join(BASENAME);
    persist_with(record,||read(&path),|new|{
        if !current(){return Err(io::ErrorKind::WouldBlock.into());}
        let json=serde_json::to_string_pretty(new).map_err(|_|io::ErrorKind::InvalidData)?;
        display_ergonomics::save_json_atomic_private(&path,&json)
    })?;
    if !current(){return Err(io::ErrorKind::WouldBlock.into());}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    fn review()->ReviewUi {
        ReviewUi{scope:Scope{visit:1,wake:2,owner:4,login:5,viewport:egui::ViewportId::ROOT},
            generation:7,ticket:11,choice:ModeChoice::Auto,identity:[3;32],
            target:Mode{width:1080,height:1920,mhz:120000},rotation:"90",last_frame:12,
            preview_frame:Some(10),keep_at:std::time::Instant::now(),decision:Some(true)}
    }
    fn final_state(r:&ReviewUi)->Readback {
        Readback{generation:8,connector:"DSI-1".into(),current:Some(r.target),rotation:"90".into(),
            identity:Some(r.identity),resolutions:vec![r.target.into()],preferred:Some(r.target.into()),
            choice:Some(r.choice),ticket:Some(r.ticket),phase:Phase::Confirmed,remaining_ms:0,detail:String::new()}
    }
    #[test]
    fn w52_internal_resolution_preference_only_exact_explicit_terminal_readback() {
        let r=review();let mut s=final_state(&r);
        assert!(confirmed(&r,&s).is_some());
        s.generation=7;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.identity=Some([4;32]);assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.current.as_mut().unwrap().mhz=60000;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.phase=Phase::Preview;assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.rotation="270".into();assert!(confirmed(&r,&s).is_none());
        s=final_state(&r);s.preferred=Some(Resolution {width:1920,height:1080});
        assert!(confirmed(&r,&s).is_none());
        assert!(confirmed(&ReviewUi{decision:Some(false),..r},&final_state(&r)).is_none());
    }
    #[test]
    fn w52_internal_resolution_preference_conflict_or_wrong_readback_not_success() {
        let r=review();let record=confirmed(&r,&final_state(&r)).unwrap();
        let disk=RefCell::new(None);
        assert!(persist_with(&record,||Ok(disk.borrow().clone()),|_|Ok(())).is_err());
        assert!(persist_with(&record,||Ok(disk.borrow().clone()),|new|{
            *disk.borrow_mut()=Some(new.clone());Ok(())
        }).is_ok());
        assert_eq!(disk.into_inner(),Some(record));
    }
}
