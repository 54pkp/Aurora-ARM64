//! Steam install scripts (`installscript.vdf`): what Steam does on a game's
//! first launch ("Running install script…"). A script sets registry keys the
//! game reads and runs programs once (anti-cheat setup, redistributables).
//! Some games don't start without them (e.g. EasyAntiCheat isn't set up).
//!
//! Like Steam, a "Run Process" step is skipped once its `HasRunKey` registry
//! value is set (Steam ran it before), and we remember what we ran ourselves
//! (`install-scripts.txt` in the data folder) instead of writing Steam's
//! machine-wide keys, which needs admin rights. On Windows that's once per
//! PC (a redistributable installs for every game); on Linux, once per Proton
//! prefix (each game has its own Windows). Native Linux games have none.
//!
//! The registry is written in its 32-bit view (`/reg:32`), as Steam does.

use model::{AppId, OwnedApp};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

// Serialize marker-file readback and appends within this process. The durable
// per-group create_new fence also excludes another process.
static MARKERS: Mutex<()> = Mutex::new(());

const DISCOVERY_FAILED:&str="Could not read the game installation script. The game was not started.";
const PLAN_FAILED:&str="The game installation script is incomplete or unsupported. The game was not started.";
const MARKER_READ_FAILED:&str="Could not verify the installation completion record. The game was not started.";
const MARKER_WRITE_FAILED:&str="Could not safely record an installation attempt. The game was not started.";
const PREVIOUS_UNCONFIRMED:&str="An earlier installation step was attempted but not confirmed. Review the installer before retrying; it will not be run again automatically.";
const MEMBER_FAILED:&str="A game installation step failed. The game was not started. Review the installer before retrying.";
const EXECUTED_UNCONFIRMED:&str="Installation ran but its completion record could not be confirmed. The game was not started; do not repeat the installer automatically.";

pub enum PendingCheck { NotApplicable, Confirmed, Rejected(&'static str), Pending(Pending) }

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum RunOutcome {
    Completed,
    Rejected(&'static str),
    PartialFailure{completed:usize,reason:&'static str},
    ExecutedUnconfirmed{completed:usize,reason:&'static str},
}
impl RunOutcome {
    pub fn into_result(self)->Result<(),&'static str>{
        match self {Self::Completed=>Ok(()),Self::Rejected(reason)|Self::PartialFailure{reason,..}|Self::ExecutedUnconfirmed{reason,..}=>Err(reason)}
    }
    pub fn completed_members(self)->usize{
        match self {Self::PartialFailure{completed,..}|Self::ExecutedUnconfirmed{completed,..}=>completed,_=>0}
    }
}
fn rejected_after(completed:usize,reason:&'static str)->RunOutcome{
    if completed==0{RunOutcome::Rejected(reason)}else{RunOutcome::PartialFailure{completed,reason}}
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod odin_install;

/// Script work left for a game, found by [`pending_checked`].
pub struct Pending {
    app: OwnedApp,
    install_dir: PathBuf,
    steps: Vec<Step>,
    root:PathBuf,
}

struct Step {
    /// For the progress text, e.g. "EasyAntiCheat".
    label: String,
    /// Remembered once done.
    key: String,
    kind: Kind,
    script:PathBuf,
    script_digest:[u8;20],
}

enum Kind {
    /// A `.reg` file's text (REGEDIT4).
    Registry(String),
    /// One or more programs (real path, args) in a single `Run Process` group.
    Run(Vec<(PathBuf, String)>),
}

const QA_SCRIPT_PRESENT: &str = "Private QA play stopped: this game declares or contains an install script. Required installation steps cannot be skipped.";
const QA_SCRIPT_UNKNOWN: &str = "Private QA play stopped: could not prove this installation has no install scripts.";
const QA_SCRIPT_SCOPE: &str = "Private QA play stopped: the private play scope could not be verified for this game.";

/// Before `pending`: only permit private QA play when the exact scoped app
/// has no script declaration and a read-only discovery can prove absence.
/// `None` from `pending` is NOT a substitute for this Result.
pub(crate) fn qa_play_check(app: &OwnedApp, install_dir: &Path) -> Result<(), String> {
    qa_play_check_scope(crate::store::qa_play_active(), crate::store::qa_play_root(app.app_id), app, install_dir)
}

fn qa_play_check_scope(active: bool, scope: std::io::Result<Option<PathBuf>>, app: &OwnedApp,
    install_dir: &Path) -> Result<(), String> {
    match scope.map_err(|_| QA_SCRIPT_SCOPE.to_owned())? {
        None if !active => return Ok(()), // Ordinary play: never scan or change the existing script path.
        Some(root) if active && root.is_absolute() && app.app_id != 0 => {}
        _ => return Err(QA_SCRIPT_SCOPE.to_owned()),
    }
    // Even empty/invalid/dangling declarations are not evidence of absence.
    if app.install_script.is_some() { return Err(QA_SCRIPT_PRESENT.to_owned()); }
    #[cfg(target_os = "linux")]
    { qa_script_discovery::check(install_dir) }
    #[cfg(not(target_os = "linux"))]
    { let _ = install_dir; Err(QA_SCRIPT_UNKNOWN.to_owned()) }
}

// The private QA scope is supported only on Linux. Never traverse through
// links/nested mounts or rely on the permissive normal discovery (`walk`
// flattens read errors and `is_script` samples only the first 256 bytes).
#[cfg(target_os = "linux")]
mod qa_script_discovery {
    use super::{QA_SCRIPT_PRESENT,QA_SCRIPT_UNKNOWN};
    use rustix::fs::{Mode,OFlags,ResolveFlags,open,openat,openat2};
    use std::fs::{self,File,Metadata,OpenOptions};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt,OpenOptionsExt};
    use std::path::{Component,Path,PathBuf};

    // Bounds are conservative rejection limits, never permission to truncate
    // discovery and call the remaining game script-free.
    const MAX_DEPTH: usize = 64;
    const MAX_ENTRIES: usize = 100_000;
    const MAX_VDF: u64 = 2 * 1024 * 1024;
    const MAX_VDF_TOTAL: u64 = 32 * 1024 * 1024;

    fn unknown<T>(_: T) -> String { QA_SCRIPT_UNKNOWN.to_owned() }

    fn fd_path(file: &File) -> PathBuf { PathBuf::from(format!("/proc/self/fd/{}",file.as_raw_fd())) }

    // Every ancestor is opened without following a symlink. The actual game
    // library can itself be a mount: only *nested* mount crossings inside the
    // selected installation are rejected by child().
    fn root(dir: &Path) -> Result<File,String> {
        let flags=OFlags::PATH|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC;
        let mut parts=dir.components();
        if parts.next()!=Some(Component::RootDir) { return Err(unknown(())); }
        let mut current=File::from(open("/",flags,Mode::empty()).map_err(unknown)?);
        let mut count=0;
        for part in parts {
            let Component::Normal(name)=part else {return Err(unknown(()))};
            current=File::from(openat(&current,name,flags,Mode::empty()).map_err(unknown)?);
            count+=1;
        }
        if count==0 {return Err(unknown(()));}
        Ok(current)
    }

    fn child(parent:&File,name:&std::ffi::OsStr)->Result<File,String> {
        openat2(parent,name,OFlags::PATH|OFlags::NOFOLLOW|OFlags::CLOEXEC,Mode::empty(),
            ResolveFlags::BENEATH|ResolveFlags::NO_SYMLINKS|ResolveFlags::NO_XDEV)
            .map(File::from).map_err(unknown)
    }

    fn unchanged(before:&Metadata,after:&Metadata)->bool {
        before.dev()==after.dev() && before.ino()==after.ino() && before.mode()==after.mode()
            && before.len()==after.len() && before.mtime()==after.mtime() && before.mtime_nsec()==after.mtime_nsec()
            && before.ctime()==after.ctime() && before.ctime_nsec()==after.ctime_nsec()
            && before.nlink()==after.nlink()
    }

    fn named_script(name:&str)->bool {
        // A script-like name alone is sufficient to deny, even if the entry
        // is a directory, link, unreadable, or has an unexpected extension.
        let compact:String=name.chars().filter(|c|c.is_ascii_alphanumeric()).map(|c|c.to_ascii_lowercase()).collect();
        compact.contains("installscript")
    }

    fn inspect_vdf(file:&File,before:&Metadata,remaining:&mut u64)->Result<(),String> {
        if !before.is_file() || before.nlink()!=1 || before.len()>MAX_VDF || before.len()>*remaining {
            return Err(unknown(()));
        }
        // Reopen the pinned regular object via our own descriptor, never by
        // its game-controlled path. NONBLOCK prevents a special-file hang.
        let mut read=OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK|libc::O_CLOEXEC)
            .open(fd_path(file)).map_err(unknown)?;
        if !unchanged(before,&read.metadata().map_err(unknown)?) {return Err(unknown(()));}
        let mut data=Vec::new();
        (&mut read).take(MAX_VDF.min(*remaining)+1).read_to_end(&mut data).map_err(unknown)?;
        if data.len() as u64!=before.len() || !unchanged(before,&read.metadata().map_err(unknown)?) {
            return Err(unknown(()));
        }
        *remaining-=data.len() as u64;
        inspect_text(&data)
    }

    pub(super) fn inspect_text(data:&[u8])->Result<(),String> {
        let text=std::str::from_utf8(data).map_err(unknown)?.trim_start_matches('\u{feff}');
        let lower=text.to_ascii_lowercase();
        // Includes, conditionals and embedded NULs may make a parser's
        // apparent empty result ambiguous. Do not resolve external files.
        if lower.contains("installscript") {return Err(QA_SCRIPT_PRESENT.to_owned());}
        if text.trim().is_empty() || text.contains('\0') || lower.contains("#include")
            || lower.contains("#base") || text.contains('[') || text.contains(']') {
            return Err(unknown(()));
        }
        let parsed=vdf::parse(text).map_err(unknown)?;
        if parsed.0.is_empty() {return Err(unknown(()));}
        fn script(obj:&vdf::Obj)->bool {
            obj.iter().any(|(key,value)|key.eq_ignore_ascii_case("installscript") || value.as_obj().is_some_and(script))
        }
        if script(&parsed) {return Err(QA_SCRIPT_PRESENT.to_owned());}
        Ok(())
    }

    fn walk(dir:&File,depth:usize,entries:&mut usize,remaining:&mut u64)->Result<(),String> {
        if depth>MAX_DEPTH {return Err(unknown(()));}
        let before=dir.metadata().map_err(unknown)?;
        if !before.is_dir() {return Err(unknown(()));}
        for entry in fs::read_dir(fd_path(dir)).map_err(unknown)? {
            let entry=entry.map_err(unknown)?;
            *entries+=1;
            if *entries>MAX_ENTRIES {return Err(unknown(()));}
            let os=entry.file_name();
            let name=os.to_str().ok_or_else(||unknown(()))?;
            if named_script(name) {return Err(QA_SCRIPT_PRESENT.to_owned());}
            let vdf_name=Path::new(name).extension().is_some_and(|ext|ext.eq_ignore_ascii_case("vdf"));
            let file=child(dir,&os)?;
            let meta=file.metadata().map_err(unknown)?;
            if meta.is_dir() {
                if vdf_name {return Err(unknown(()));}
                walk(&file,depth+1,entries,remaining)?;
            } else if meta.is_file() {
                if vdf_name {inspect_vdf(&file,&meta,remaining)?;}
            } else {
                return Err(unknown(())); // links, FIFOs, sockets, devices: unknown even with ordinary-looking names
            }
            let latest=child(dir,&os)?.metadata().map_err(unknown)?;
            if !unchanged(&meta,&latest) {return Err(unknown(()));}
        }
        if !unchanged(&before,&dir.metadata().map_err(unknown)?) {return Err(unknown(()));}
        Ok(())
    }

    pub(super) fn check(install_dir:&Path)->Result<(),String> {
        let dir=root(install_dir)?;
        let before=dir.metadata().map_err(unknown)?;
        let mut entries=0;
        let mut remaining=MAX_VDF_TOTAL;
        walk(&dir,0,&mut entries,&mut remaining)?;
        if !unchanged(&before,&root(install_dir)?.metadata().map_err(unknown)?) {return Err(unknown(()));}
        Ok(())
    }
}

/// Full, read-only discovery and planning. Missing/malformed members,
/// uncertain marker state and unsafe declarations are explicit launch errors.
pub fn pending_checked(app:&OwnedApp,install_dir:&Path)->PendingCheck{
    if crate::store::qa_play_active(){
        return match qa_play_check(app,install_dir){
            Ok(())=>PendingCheck::NotApplicable,
            Err(e)=>PendingCheck::Rejected(if e==QA_SCRIPT_PRESENT{QA_SCRIPT_PRESENT}else if e==QA_SCRIPT_SCOPE{QA_SCRIPT_SCOPE}else{QA_SCRIPT_UNKNOWN}),
        };
    }
    if app.app_id==0{return PendingCheck::Rejected(PLAN_FAILED);}
    // An actual native build is not a Windows installer target. Do not call
    // in_prefix to guess applicability: it can fail or prepare a prefix.
    #[cfg(not(windows))]
    if crate::launch::native_build(app,install_dir).is_some_and(|(native,_)|native){return PendingCheck::NotApplicable;}
    match prepare_checked(app,install_dir){
        Ok((_,false))=>PendingCheck::NotApplicable,
        Ok((p,true)) if p.steps.is_empty()=>PendingCheck::Confirmed,
        Ok((p,true))=>PendingCheck::Pending(p),
        Err(reason)=>PendingCheck::Rejected(reason),
    }
}

fn prepare_checked(app:&OwnedApp,install_dir:&Path)->Result<(Pending,bool),&'static str>{
    let root=std::fs::canonicalize(install_dir).map_err(|_|DISCOVERY_FAILED)?;
    if !root.is_dir(){return Err(DISCOVERY_FAILED);}
    let scripts=find_checked(app,&root)?;
    let mut pending=Pending{app:app.clone(),install_dir:install_dir.to_path_buf(),steps:Vec::new(),root:root.clone()};
    if scripts.is_empty(){return Ok((pending,false));}
    let markers=MarkerStore::production()?;
    let done=markers.load_done()?;
    let mut applicable=false;
    let mut keys=BTreeSet::new();
    let scope=scope(app.app_id);
    for script in scripts{
        let text=read_script(&script)?;
        let kv=parse_script(&text)?;
        let root_obj=object_field(&kv,"installscript")?.ok_or(PLAN_FAILED)?;
        let plan=plan_checked(root_obj,&script,&text,&root,&scope,app,&done,&markers,
            |key,name|has_run_value_checked(app,&root,key,name))?;
        applicable|=plan.1;
        for step in plan.0{
            if !keys.insert(step.key.clone()){return Err(PLAN_FAILED);}
            pending.steps.push(step);
        }
    }
    Ok((pending,applicable))
}

fn digest(bytes:&[u8])->[u8;20]{use sha1::Digest;sha1::Sha1::digest(bytes).into()}
fn prevalidate(p:&Pending,step:&Step)->Result<(),&'static str>{
    if std::fs::canonicalize(&p.install_dir).ok().as_ref()!=Some(&p.root){return Err(PLAN_FAILED);}
    let path=step.script.strip_prefix(&p.root).map_err(|_|PLAN_FAILED)?;
    if resolve_inside_install_dir(&p.root,path.to_str().ok_or(PLAN_FAILED)?).as_ref()!=Some(&step.script)
        ||digest(read_script(&step.script)?.as_bytes())!=step.script_digest{return Err(PLAN_FAILED);}
    if let Kind::Run(procs)=&step.kind{
        for (exe,_) in procs{
            let relative=exe.strip_prefix(&p.root).map_err(|_|PLAN_FAILED)?;
            if resolve_inside_install_dir(&p.root,relative.to_str().ok_or(PLAN_FAILED)?).as_ref()!=Some(exe){return Err(PLAN_FAILED);}
        }
    }
    Ok(())
}

/// Same execution contract used by ordinary and supervised Odin launches.
/// Every whole group is fenced before its first member can cause side effects.
fn execute_checked_with(p:&Pending,mut progress:impl FnMut(&str)->Result<(),&'static str>,
    mut permit:impl FnMut()->Result<(),&'static str>,mut validate:impl FnMut(&Pending,&Step)->Result<(),&'static str>,
    mut begin:impl FnMut(&str)->Result<(),&'static str>,mut finish:impl FnMut(&str)->Result<(),&'static str>,
    mut action:impl FnMut(&Pending,&Step,usize)->Result<(),String>,mut observed:impl FnMut(usize,bool))->RunOutcome{
    let mut completed=0;
    // Validate the entire batch before any installer/registry side effect.
    for step in &p.steps{
        if let Err(reason)=validate(p,step){return RunOutcome::Rejected(reason);}
    }
    for step in &p.steps{
        if let Err(reason)=permit().and_then(|_|progress(&step.label)).and_then(|_|validate(p,step)).and_then(|_|begin(&step.key)){
            return rejected_after(completed,reason);
        }
        // A durable start fence exists; any subsequent uncertainty must not
        // replay this group, even after process exit/restart.
        observed(completed,true);
        let members=match &step.kind{Kind::Registry(_)=>1,Kind::Run(procs)=>procs.len()};
        if members==0{return RunOutcome::ExecutedUnconfirmed{completed,reason:PLAN_FAILED};}
        for index in 0..members{
            if let Err(reason)=permit().and_then(|_|validate(p,step)){
                return RunOutcome::ExecutedUnconfirmed{completed,reason};
            }
            if action(p,step,index).is_err(){
                return RunOutcome::PartialFailure{completed,reason:MEMBER_FAILED};
            }
            completed+=1;
            observed(completed,true);
        }
        if let Err(reason)=permit(){return RunOutcome::ExecutedUnconfirmed{completed,reason};}
        if finish(&step.key).is_err(){return RunOutcome::ExecutedUnconfirmed{completed,reason:EXECUTED_UNCONFIRMED};}
    }
    RunOutcome::Completed
}
fn execute_member(p:&Pending,step:&Step,index:usize)->Result<(),String>{
    match &step.kind{
        Kind::Registry(text) if index==0=>import(&p.app,&p.install_dir,text),
        Kind::Run(procs)=>procs.get(index).ok_or_else(||PLAN_FAILED.to_owned()).and_then(|(exe,args)|run_process(&p.app,&p.install_dir,exe,args)),
        _=>Err(PLAN_FAILED.into()),
    }
}
pub fn run_checked(p:Pending,mut progress:impl FnMut(&str))->RunOutcome{
    if crate::store::qa_play_active(){return RunOutcome::Rejected(QA_SCRIPT_SCOPE);}
    let markers=match MarkerStore::production(){Ok(m)=>m,Err(reason)=>return RunOutcome::Rejected(reason)};
    execute_checked_with(&p,|label|{progress(label);Ok(())},||Ok(()),prevalidate,
        |key|markers.begin(key),|key|markers.finish(key),execute_member,|_,_|{})
}

/// Resolve a relative path strictly inside `install_dir` (no `..`, no absolute
/// paths, no symlink escape).
fn resolve_inside_install_dir(install_dir: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\0') || rel.contains(':') || rel.starts_with('/') || rel.starts_with('\\') {
        return None;
    }
    let canon_root = std::fs::canonicalize(install_dir).ok()?;
    let mut cur = canon_root.clone();
    let mut pushed = false;
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        pushed = true;
    }
    if !pushed {
        return None;
    }
    let canon = std::fs::canonicalize(&cur).ok()?;
    (canon.starts_with(&canon_root) && canon != canon_root && canon.is_file()).then_some(canon)
}

/// The game's scripts: the one its app info names, and any other
/// `installscript` files near the top of its folder (most games only flag
/// theirs in the depot manifest).
const MAX_SCRIPT: u64=2*1024*1024;
fn read_script(path:&Path)->Result<String,&'static str>{
    use std::io::Read;
    let before=std::fs::symlink_metadata(path).map_err(|_|DISCOVERY_FAILED)?;
    if !before.is_file()||before.file_type().is_symlink()||before.len()>MAX_SCRIPT{return Err(DISCOVERY_FAILED);}
    let file=std::fs::File::open(path).map_err(|_|DISCOVERY_FAILED)?;
    let mut data=Vec::new();
    file.take(MAX_SCRIPT+1).read_to_end(&mut data).map_err(|_|DISCOVERY_FAILED)?;
    if data.len() as u64!=before.len()||data.len() as u64>MAX_SCRIPT{return Err(DISCOVERY_FAILED);}
    String::from_utf8(data).map_err(|_|DISCOVERY_FAILED)
}
fn script_name(path:&Path)->bool{
    path.file_name().and_then(|s|s.to_str()).is_some_and(|n|n.chars().filter(|c|c.is_ascii_alphanumeric()).map(|c|c.to_ascii_lowercase()).collect::<String>().contains("installscript"))
}
fn find_checked(app:&OwnedApp,install_dir:&Path)->Result<Vec<PathBuf>,&'static str>{
    let mut out=Vec::new();
    if let Some(rel)=&app.install_script{
        out.push(resolve_inside_install_dir(install_dir,rel).ok_or(DISCOVERY_FAILED)?);
    }
    let mut count=0usize;
    walk_checked(install_dir,0,&mut count,&mut out)?;
    out.sort();out.dedup();Ok(out)
}
fn walk_checked(dir:&Path,depth:u32,count:&mut usize,out:&mut Vec<PathBuf>)->Result<(),&'static str>{
    for entry in std::fs::read_dir(dir).map_err(|_|DISCOVERY_FAILED)?{
        let entry=entry.map_err(|_|DISCOVERY_FAILED)?;
        *count+=1;if *count>100_000{return Err(DISCOVERY_FAILED);}
        let path=entry.path();
        let kind=entry.file_type().map_err(|_|DISCOVERY_FAILED)?;
        let vdf=path.extension().is_some_and(|x|x.eq_ignore_ascii_case("vdf"));
        if kind.is_symlink()&&(vdf||script_name(&path)){return Err(DISCOVERY_FAILED);}
        if kind.is_dir()&&script_name(&path){return Err(DISCOVERY_FAILED);}
        if kind.is_dir()&&depth<3{walk_checked(&path,depth+1,count,out)?;}
        else if kind.is_file()&&vdf{
            let text=read_script(&path)?;
            // Recognize comments/BOM before the key and reject an explicitly
            // script-like corrupt file instead of silently ignoring it.
            if script_name(&path)||text.to_ascii_lowercase().contains("installscript"){
                let kv=parse_script(&text)?;
                if object_field(&kv,"installscript")?.is_some(){out.push(path);}
                else if script_name(&path){return Err(PLAN_FAILED);}
            }
        }else if script_name(&path){return Err(DISCOVERY_FAILED);}
    }
    Ok(())
}
fn parse_script(text:&str)->Result<vdf::Obj,&'static str>{
    let text=text.trim_start_matches('\u{feff}');
    let lower=text.to_ascii_lowercase();
    if text.trim().is_empty()||text.contains('\0')||lower.contains("#include")||lower.contains("#base"){return Err(PLAN_FAILED);}
    vdf::parse(text).map_err(|_|PLAN_FAILED)
}
fn field<'a>(o:&'a vdf::Obj,key:&str)->Result<Option<&'a vdf::Value>,&'static str>{
    let mut entries=o.iter().filter(|(k,_)|k.eq_ignore_ascii_case(key));
    let first=entries.next().map(|(_,v)|v);
    if entries.next().is_some(){return Err(PLAN_FAILED);}Ok(first)
}
fn object_field<'a>(o:&'a vdf::Obj,key:&str)->Result<Option<&'a vdf::Obj>,&'static str>{
    field(o,key)?.map(|v|v.as_obj().ok_or(PLAN_FAILED)).transpose()
}
fn str_field<'a>(o:&'a vdf::Obj,key:&str)->Result<Option<&'a str>,&'static str>{
    field(o,key)?.map(|v|v.as_str().ok_or(PLAN_FAILED)).transpose()
}
fn unique_fields(o:&vdf::Obj)->Result<(),&'static str>{
    let mut names=BTreeSet::new();
    if o.iter().all(|(name,_)|names.insert(name.to_ascii_lowercase())){Ok(())}else{Err(PLAN_FAILED)}
}

/// Where "already done" applies: the whole PC on Windows, the game's
/// prefix on Linux.
fn scope(app: AppId) -> String {
    if cfg!(windows) { "pc".into() } else { format!("app{app}") }
}

#[allow(clippy::too_many_arguments)]
fn plan_checked(root:&vdf::Obj,script:&Path,text:&str,install_dir:&Path,scope:&str,_app:&OwnedApp,done:&BTreeSet<String>,
    markers:&MarkerStore,mut has_run:impl FnMut(&str,&str)->Result<Option<u64>,&'static str>)->Result<(Vec<Step>,bool),&'static str>{
    unique_fields(root)?;
    for (name,_) in root.iter(){
        if !["registry","run process","run process on uninstall"].iter().any(|k|name.eq_ignore_ascii_case(k)){return Err(PLAN_FAILED);}
    }
    let mut steps=Vec::new();let mut applicable=false;
    let vars=Vars::new(install_dir);
    let proof=digest(text.as_bytes());
    if let Some(reg)=object_field(root,"registry")?{
        validate_registry(reg,&vars)?;
        let generated=reg_file(reg,&vars);
        if generated.lines().count()>2{
            applicable=true;
            let stamp=std::fs::metadata(script).and_then(|m|m.modified()).ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_secs()).ok_or(DISCOVERY_FAILED)?;
            let key=format!("{scope}|reg|{}|{stamp}",script.display());
            if !done.contains(&key){
                markers.require_unstarted(&key)?;
                steps.push(Step{label:"Registry".into(),key,kind:Kind::Registry(generated),script:script.to_path_buf(),script_digest:proof});
            }
        }
    }
    if let Some(runs)=object_field(root,"run process")?{
        unique_fields(runs)?;
        for (name,v) in runs.iter(){
            let o=v.as_obj().ok_or(PLAN_FAILED)?;
            unique_fields(o)?;
            if let Some(req)=object_field(o,"requirement_os")?{
                unique_fields(req)?;
                if req.iter().any(|(k,_)|!k.eq_ignore_ascii_case("is64bitwindows")){return Err(PLAN_FAILED);}
                if let Some(bit)=str_field(req,"is64bitwindows")?{
                    if !matches!(bit.trim(),"0"|"1"){return Err(PLAN_FAILED);}
                    if bit.trim()=="0"{continue;}
                }
            }
            applicable=true;
            let has_run_key=str_field(o,"hasrunkey")?.unwrap_or_default();
            if !has_run_key.is_empty()&&!is_safe_reg_key(has_run_key){return Err(PLAN_FAILED);}
            if has_reg_control(name){return Err(PLAN_FAILED);}
            let minimum=str_field(o,"minimumhasrunvalue")?.map(|v|v.trim().parse::<u64>().ok().filter(|n|*n>0).ok_or(PLAN_FAILED)).transpose()?.unwrap_or(1);
            let key=format!("{scope}|run|{}|{name}",if has_run_key.is_empty(){script.display().to_string()}else{has_run_key.to_lowercase()});
            // Validate all actual members before considering a persisted
            // completion record; a shortened/partially parsed group is invalid.
            let mut procs=Vec::new();
            let mut indexes=BTreeSet::new();let mut commands=BTreeSet::new();
            for (key,v) in o.iter(){
                let lower=key.to_ascii_lowercase();
                if let Some((field,index))=lower.split_once(' ').filter(|(field,_)|matches!(*field,"process"|"command")){
                    let n=index.parse::<usize>().ok().filter(|n|(1..=64).contains(n)&&n.to_string()==index).ok_or(PLAN_FAILED)?;
                    if v.as_str().is_none(){return Err(PLAN_FAILED);}
                    if field=="process"{indexes.insert(n);}else{commands.insert(n);}
                }else if !["hasrunkey","minimumhasrunvalue","requirement_os"].contains(&lower.as_str()){
                    return Err(PLAN_FAILED);
                }
            }
            if indexes.is_empty()||!indexes.iter().copied().eq(1..=indexes.len())||!commands.is_subset(&indexes){return Err(PLAN_FAILED);}
            for n in indexes{
                let process=str_field(o,&format!("process {n}"))?.ok_or(PLAN_FAILED)?;
                let exe=vars.real_path(&vars.expand(process)).ok_or(PLAN_FAILED)?;
                let args=vars.expand(str_field(o,&format!("command {n}"))?.unwrap_or_default());
                if args.contains(['\0','\r','\n'])||args.chars().filter(|c|*c=='"').count()%2!=0{return Err(PLAN_FAILED);}
                procs.push((exe,args));
            }
            if done.contains(&key){continue;}
            // A durable unresolved attempt is never overridden by a later
            // opaque HasRunKey result for just one member of the group.
            markers.require_unstarted(&key)?;
            if !has_run_key.is_empty()&&has_run(has_run_key,name)?.is_some_and(|v|v>=minimum){continue;}
            steps.push(Step{label:name.to_owned(),key,kind:Kind::Run(procs),script:script.to_path_buf(),script_digest:proof});
        }
    }
    Ok((steps,applicable))
}

fn validate_registry(reg:&vdf::Obj,vars:&Vars)->Result<(),&'static str>{
    unique_fields(reg)?;
    fn values(o:&vdf::Obj,vars:&Vars)->Result<(),&'static str>{
        unique_fields(o)?;
        for (kind,value) in o.iter(){
            if !kind.eq_ignore_ascii_case("string")&&!kind.eq_ignore_ascii_case("dword"){return Err(PLAN_FAILED);}
            let rows=value.as_obj().ok_or(PLAN_FAILED)?;
            unique_fields(rows)?;
            for (name,val) in rows.iter(){
                let val=val.as_str().ok_or(PLAN_FAILED)?;
                if has_reg_control(name){return Err(PLAN_FAILED);}
                if kind.eq_ignore_ascii_case("string"){
                    if has_reg_control(&vars.expand(val)){return Err(PLAN_FAILED);}
                }else{
                    let n=val.trim().parse::<i64>().map_err(|_|PLAN_FAILED)?;
                    if !(i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&n){return Err(PLAN_FAILED);}
                }
            }
        }
        Ok(())
    }
    for (key,v) in reg.iter(){
        if !is_safe_reg_key(key){return Err(PLAN_FAILED);}
        let o=v.as_obj().ok_or(PLAN_FAILED)?;
        unique_fields(o)?;
        let mut standard=vdf::Obj::default();
        for (kind,val) in o.iter(){
            if kind.eq_ignore_ascii_case("english"){values(val.as_obj().ok_or(PLAN_FAILED)?,vars)?;}
            else if crate::game_language::platform_key(kind)&&!kind.eq_ignore_ascii_case("english"){
                // Non-English sections are intentionally non-applicable,
                // preserving the existing English-only execution boundary.
                if val.as_obj().is_none(){return Err(PLAN_FAILED);}
            }else{standard.0.push((kind.to_owned(),val.clone()));}
        }
        values(&standard,vars)?;
    }
    Ok(())
}

/// `Requirement_OS`: only "64-bit Windows" (or 32-bit) matters here; the
/// prefix and every Windows we run on is 64-bit.
fn os_ok(o: &vdf::Obj) -> bool {
    match o.obj("requirement_os").and_then(|r| r.str("is64bitwindows")) {
        Some(v) => v.trim() != "0",
        None => true,
    }
}

/// `%INSTALLDIR%` and friends, as the game sees them.
struct Vars {
    install_dir: PathBuf,
}

impl Vars {
    fn new(install_dir: &Path) -> Self {
        Self { install_dir: install_dir.to_path_buf() }
    }

    /// A Windows path for something on this disk (Linux: Wine's `Z:` drive).
    fn win_path(p: &Path) -> String {
        if cfg!(windows) { p.display().to_string() } else { format!("Z:{}", p.display().to_string().replace('/', "\\")) }
    }

    fn expand(&self, s: &str) -> String {
        let install = Self::win_path(&self.install_dir);
        let windir = if cfg!(windows) { std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) } else { "C:\\windows".into() };
        let mut out = s.to_string();
        for (var, value) in [("%INSTALLDIR%", install.as_str()), ("%ROOTDRIVE%", "C:"), ("%WINDIR%", windir.as_str()), ("%LANGUAGE%", "english")] {
            out = replace_ci(&out, var, value);
        }
        out
    }

    /// The real file for an expanded Windows path strictly inside the install folder.
    fn real_path(&self, win: &str) -> Option<PathBuf> {
        let install = Self::win_path(&self.install_dir);
        let prefix = win.get(..install.len())?;
        if !prefix.eq_ignore_ascii_case(&install) {
            return None;
        }
        let rest = &win[install.len()..];
        if !rest.is_empty() && !rest.starts_with(['\\', '/']) {
            return None;
        }
        let rel = rest.trim_start_matches(['\\', '/']);
        resolve_inside_install_dir(&self.install_dir, rel)
    }
}

fn is_safe_reg_key(key: &str) -> bool {
    if key.is_empty()
        || key.contains(['\r', '\n', '\0', '[', ']'])
        || key.chars().any(char::is_control)
    {
        return false;
    }
    let norm = key.replace('/', "\\");
    let lower = norm.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("hkey_local_machine\\software\\")
        .or_else(|| lower.strip_prefix("hkey_current_user\\software\\"))
    else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with("microsoft\\windows\\currentversion\\run")
        && !rest.starts_with("microsoft\\windows nt\\currentversion\\image file execution options")
        && !rest.starts_with("wow6432node\\microsoft\\windows\\currentversion\\run")
        && !rest.starts_with("wow6432node\\microsoft\\windows nt\\currentversion\\image file execution options")
}

fn has_reg_control(s: &str) -> bool {
    s.contains(['\r', '\n', '\0']) || s.chars().any(char::is_control)
}

fn replace_ci(s: &str, var: &str, value: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let needle = var.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while let Some(at) = lower[i..].find(&needle) {
        out.push_str(&s[i..i + at]);
        out.push_str(value);
        i += at + needle.len();
    }
    out.push_str(&s[i..]);
    out
}

/// The `Registry` section as a `.reg` file: string and dword values, with
/// the English ones of language-specific keys.
fn reg_file(reg: &vdf::Obj, vars: &Vars) -> String {
    let mut out = String::from("REGEDIT4\r\n\r\n");
    for (key, v) in reg.iter() {
        if !is_safe_reg_key(key) {
            tracing::warn!("install script: skipping disallowed registry key {:?}", key);
            continue;
        }
        let Some(o) = v.as_obj() else { continue };
        let mut lines = Vec::new();
        for src in [Some(o), o.obj("english")].into_iter().flatten() {
            for (kind, values) in src.iter() {
                let Some(values) = values.as_obj() else { continue };
                for (name, value) in values.iter() {
                    let Some(value) = value.as_str() else { continue };
                    if has_reg_control(name) {
                        continue;
                    }
                    let name = if name.is_empty() { "@".to_string() } else { format!("\"{}\"", esc(name)) };
                    if kind.eq_ignore_ascii_case("string") {
                        let expanded = vars.expand(value);
                        if has_reg_control(&expanded) {
                            continue;
                        }
                        lines.push(format!("{name}=\"{}\"", esc(&expanded)));
                    } else if kind.eq_ignore_ascii_case("dword") {
                        let n: i64 = value.trim().parse().unwrap_or(0);
                        lines.push(format!("{name}=dword:{:08x}", n as u32));
                    }
                }
            }
        }
        if !lines.is_empty() {
            out.push_str(&format!("[{key}]\r\n{}\r\n\r\n", lines.join("\r\n")));
        }
    }
    out
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The value `name` under a `HasRunKey` (Steam sets it once a step ran).
fn has_run_value_checked(app:&OwnedApp,install_dir:&Path,key:&str,name:&str)->Result<Option<u64>,&'static str>{
    if !is_safe_reg_key(key)||has_reg_control(name){return Err(PLAN_FAILED);}
    #[cfg(windows)]
    {
        let _=(app,install_dir);
        // Query only the same 32-bit registry view as the original reg query.
        // Unlike reg.exe's generic exit 1, Win32 distinguishes absent from
        // denied/unreadable state. No writes or elevation.
        #[link(name="advapi32")]
        unsafe extern "system"{
            fn RegOpenKeyExW(key:isize,sub:*const u16,options:u32,access:u32,result:*mut isize)->i32;
            fn RegQueryValueExW(key:isize,name:*const u16,reserved:*mut u32,kind:*mut u32,data:*mut u8,size:*mut u32)->i32;
            fn RegCloseKey(key:isize)->i32;
        }
        let (hive,sub)=key.split_once('\\').ok_or(PLAN_FAILED)?;
        let hive=if hive.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE"){0x80000002u32 as i32 as isize}
            else if hive.eq_ignore_ascii_case("HKEY_CURRENT_USER"){0x80000001u32 as i32 as isize}else{return Err(PLAN_FAILED);};
        let wide=|v:&str|v.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
        let sub=wide(sub);let name=wide(name);let mut handle=0isize;
        let rc=unsafe{RegOpenKeyExW(hive,sub.as_ptr(),0,0x0200|1,&mut handle)};
        if matches!(rc,2|3){return Ok(None);}
        if rc!=0||handle==0{return Err(MARKER_READ_FAILED);}
        let mut kind=0u32;let mut value=0u32;let mut size=4u32;
        let rc=unsafe{RegQueryValueExW(handle,name.as_ptr(),std::ptr::null_mut(),&mut kind,(&mut value as *mut u32).cast(),&mut size)};
        unsafe{RegCloseKey(handle);}
        if matches!(rc,2|3){Ok(None)}
        else if rc==0&&kind==4&&size==4{Ok(Some(u64::from(value)))}
        else{Err(MARKER_READ_FAILED)}
    }
    #[cfg(not(windows))]
    {
        let pfx=local::compat::compat_data(install_dir,app.app_id).ok_or(PLAN_FAILED)?.join("pfx");
        let (file,sub)=match key.split_once('\\'){
            Some((hive,sub)) if hive.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE")=>("system.reg",sub),
            Some((hive,sub)) if hive.eq_ignore_ascii_case("HKEY_CURRENT_USER")=>("user.reg",sub),
            _=>return Err(PLAN_FAILED),
        };
        match std::fs::symlink_metadata(&pfx){
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
            Ok(m) if m.is_dir()&&!m.file_type().is_symlink()=>{},
            _=>return Err(MARKER_READ_FAILED),
        }
        let path=pfx.join(file);
        let meta=std::fs::symlink_metadata(&path).map_err(|_|MARKER_READ_FAILED)?;
        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>64*1024*1024{return Err(MARKER_READ_FAILED);}
        let text=std::fs::read_to_string(path).map_err(|_|MARKER_READ_FAILED)?;
        let wow=match sub.split_once('\\'){
            Some((first,rest)) if first.eq_ignore_ascii_case("software")=>format!("Software\\Wow6432Node\\{rest}"),
            _=>sub.to_string(),
        };
        let direct=reg_text_dword_checked(&text,sub,name)?;
        let redirected=reg_text_dword_checked(&text,&wow,name)?;
        Ok(redirected.or(direct))
    }
}
#[cfg(not(windows))]
fn reg_text_dword_checked(text:&str,key:&str,name:&str)->Result<Option<u64>,&'static str>{
    let header=format!("[{}]",key.replace('\\',"\\\\")).to_ascii_lowercase();
    let want=format!("\"{}\"=",esc(name)).to_ascii_lowercase();
    let mut in_key=false;let mut found=None;
    for line in text.lines(){
        if line.starts_with('['){in_key=line.to_ascii_lowercase().starts_with(&header);continue;}
        if !in_key{continue;}
        let lower=line.to_ascii_lowercase();
        if let Some(value)=lower.strip_prefix(&want){
            if found.is_some(){return Err(MARKER_READ_FAILED);}
            let hex=value.strip_prefix("dword:").ok_or(MARKER_READ_FAILED)?.trim();
            let n=u32::from_str_radix(hex,16).map_err(|_|MARKER_READ_FAILED)?;
            found=Some(u64::from(n));
        }
    }
    Ok(found)
}

/// A dword in a Wine `.reg` file (`[Key\\Sub] …` then `"name"=dword:…`).
#[cfg(not(windows))]
fn reg_text_dword(text: &str, key: &str, name: &str) -> Option<u64> {
    let header = format!("[{}]", key.replace('\\', "\\\\")).to_ascii_lowercase();
    let mut lines = text.lines().skip_while(|l| !l.to_ascii_lowercase().starts_with(&header));
    lines.next()?;
    let want = format!("\"{}\"=dword:", name.to_ascii_lowercase());
    lines.take_while(|l| !l.starts_with('[')).find_map(|l| l.to_ascii_lowercase().strip_prefix(&want).and_then(|h| u64::from_str_radix(h.trim(), 16).ok()))
}

/// `reg import` of the script's keys (an admin prompt on Windows when it
/// writes to HKEY_LOCAL_MACHINE and a plain import isn't allowed).
fn import(app: &OwnedApp, install_dir: &Path, text: &str) -> Result<(), String> {
    let file = data_dir().join(format!("installscript-{}.reg", app.app_id));
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    let result = (|| {
        #[cfg(windows)]
        {
            let _ = install_dir;
            let path = file.display().to_string();
            // A nonzero import can have applied earlier registry values.
            // Do not blindly repeat it elevated. Only a verified pre-spawn
            // ERROR_ELEVATION_REQUIRED may take the existing elevation path.
            return match quiet(Command::new("reg").args(["import",&path,"/reg:32"])).status(){
                Ok(status) if status.success()=>Ok(()),
                Ok(_)=>Err("registry import failed or partially applied".into()),
                Err(e) if e.raw_os_error()==Some(740)=>elevated::run_wait(Path::new("reg.exe"),&format!("import \"{path}\" /reg:32"),&data_dir()),
                Err(e)=>Err(e.to_string()),
            };
        }
        #[cfg(not(windows))]
        {
            let args = ["import".to_string(), Vars::win_path(&file), "/reg:32".to_string()];
            let mut cmd = crate::launch::in_prefix(app, install_dir, "reg", &args).ok_or("not a Proton game")?;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            crate::odin_uri::attach(app.app_id, &mut cmd, &[])?;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            odin_install::before_spawn(app.app_id)?;
            let status = quiet(&mut cmd).status().map_err(|e| e.to_string())?;
            if status.success() { Ok(()) } else { Err(format!("reg import exited with {status}")) }
        }
    })();
    let _ = std::fs::remove_file(&file);
    result
}

fn installer_exit_ok(code: Option<i32>) -> bool {
    // 0 = success, 3010 = ERROR_SUCCESS_REBOOT_REQUIRED (common for VC++/DX redists).
    matches!(code, Some(0 | 3010))
}

/// Run one program and wait for it (an admin prompt on Windows when it asks
/// for one, like most redistributable installers).
fn run_process(app: &OwnedApp, install_dir: &Path, exe: &Path, args: &str) -> Result<(), String> {
    let dir = exe.parent().unwrap_or(install_dir).to_path_buf();
    let split = split_args(args);
    #[cfg(windows)]
    {
        let _ = app;
        match quiet(Command::new(exe).args(&split).current_dir(&dir)).status() {
            Ok(s) => {
                tracing::info!("{} exited with {s}", exe.display());
                if installer_exit_ok(s.code()) {
                    Ok(())
                } else {
                    Err(format!("{} exited with {s}", exe.display()))
                }
            }
            // ERROR_ELEVATION_REQUIRED
            Err(e) if e.raw_os_error() == Some(740) => elevated::run_wait(exe, args, &dir),
            Err(e) => Err(e.to_string()),
        }
    }
    #[cfg(not(windows))]
    {
        let is_batch = exe.extension().is_some_and(|x| x.eq_ignore_ascii_case("cmd") || x.eq_ignore_ascii_case("bat"));
        let mut cmd = if is_batch {
            let mut a = vec!["/c".to_string(), Vars::win_path(exe)];
            a.extend(split);
            crate::launch::in_prefix(app, install_dir, "cmd", &a)
        } else {
            crate::launch::in_prefix(app, install_dir, &exe.display().to_string(), &split)
        }
        .ok_or("not a Proton game")?;
        cmd.current_dir(&dir);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_uri::attach(app.app_id, &mut cmd, &[])?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        odin_install::before_spawn(app.app_id)?;
        let status = quiet(&mut cmd).status().map_err(|e| e.to_string())?;
        tracing::info!("{} exited with {status}", exe.display());
        if installer_exit_ok(status.code()) {
            Ok(())
        } else {
            Err(format!("{} exited with {status}", exe.display()))
        }
    }
}

fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// No console window on Windows; output isn't ours to show.
fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
}

fn data_dir() -> PathBuf {
    let dir = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").map(|d| d.data_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

const MAX_MARKER_BYTES:u64=16*1024*1024;
struct MarkerStore{dir:PathBuf}
impl MarkerStore{
    fn production()->Result<Self,&'static str>{
        let dir=directories::ProjectDirs::from("dev","SteamInRust","SteamInRust").map(|d|d.data_dir().to_path_buf()).ok_or(MARKER_READ_FAILED)?;
        Ok(Self{dir})
    }
    fn done_path(&self)->PathBuf{self.dir.join("install-scripts.txt")}
    fn attempt_dir(&self)->PathBuf{self.dir.join("install-script-attempts")}
    fn key_valid(key:&str)->bool{!key.is_empty()&&key.len()<=8192&&!key.chars().any(char::is_control)}
    fn attempt_path(&self,key:&str)->Result<PathBuf,&'static str>{
        if !Self::key_valid(key){return Err(PLAN_FAILED);}
        let hash=digest(key.as_bytes()).iter().map(|b|format!("{b:02x}")).collect::<String>();
        Ok(self.attempt_dir().join(format!("{hash}.started")))
    }
    fn load_done(&self)->Result<BTreeSet<String>,&'static str>{
        use std::io::Read;
        let path=self.done_path();
        let meta=match std::fs::symlink_metadata(&path){
            Ok(m)=>m,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(BTreeSet::new()),Err(_)=>return Err(MARKER_READ_FAILED),
        };
        if !meta.is_file()||meta.file_type().is_symlink()||meta.len()>MAX_MARKER_BYTES{return Err(MARKER_READ_FAILED);}
        let mut data=String::new();
        std::fs::File::open(path).map_err(|_|MARKER_READ_FAILED)?.take(MAX_MARKER_BYTES+1).read_to_string(&mut data).map_err(|_|MARKER_READ_FAILED)?;
        if data.len() as u64!=meta.len()||(!data.is_empty()&&!data.ends_with('\n')){return Err(MARKER_READ_FAILED);}
        if data.lines().any(|key|!Self::key_valid(key)){return Err(MARKER_READ_FAILED);}
        Ok(data.lines().map(str::to_owned).collect())
    }
    fn require_unstarted(&self,key:&str)->Result<(),&'static str>{
        match std::fs::symlink_metadata(self.attempt_path(key)?){
            Ok(_)=>Err(PREVIOUS_UNCONFIRMED),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(()),
            Err(_)=>Err(MARKER_READ_FAILED),
        }
    }
    fn sync_dir(path:&Path)->Result<(),&'static str>{
        #[cfg(unix)]
        {std::fs::File::open(path).and_then(|f|f.sync_all()).map_err(|_|MARKER_WRITE_FAILED)?;}
        #[cfg(not(unix))]
        let _=path;
        Ok(())
    }
    fn begin(&self,key:&str)->Result<(),&'static str>{
        use std::io::Write;
        let _lock=MARKERS.lock().map_err(|_|MARKER_WRITE_FAILED)?;
        if self.load_done()?.contains(key){return Err(MARKER_READ_FAILED);}
        self.require_unstarted(key)?;
        let dir=self.attempt_dir();
        std::fs::create_dir_all(&dir).map_err(|_|MARKER_WRITE_FAILED)?;
        let meta=std::fs::symlink_metadata(&dir).map_err(|_|MARKER_WRITE_FAILED)?;
        if !meta.is_dir()||meta.file_type().is_symlink(){return Err(MARKER_WRITE_FAILED);}
        let path=self.attempt_path(key)?;
        let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|_|MARKER_WRITE_FAILED)?;
        // Any failure leaves the fence intact. Never remove and replay an
        // uncertain attempt. Sync before allowing the first member to start.
        file.write_all(key.as_bytes()).and_then(|_|file.sync_all()).map_err(|_|MARKER_WRITE_FAILED)?;
        Self::sync_dir(&dir)?;Self::sync_dir(&self.dir)?;
        if let Some(parent)=self.dir.parent(){Self::sync_dir(parent)?;}
        if std::fs::read_to_string(&path).ok().as_deref()!=Some(key){return Err(MARKER_WRITE_FAILED);}
        Ok(())
    }
    fn finish(&self,key:&str)->Result<(),&'static str>{
        use std::io::Write;
        let _lock=MARKERS.lock().map_err(|_|MARKER_WRITE_FAILED)?;
        let path=self.attempt_path(key)?;
        if std::fs::read_to_string(path).ok().as_deref()!=Some(key){return Err(PREVIOUS_UNCONFIRMED);}
        let done=self.load_done()?;
        if !done.contains(key){
            let mut file=std::fs::OpenOptions::new().create(true).append(true).open(self.done_path()).map_err(|_|MARKER_WRITE_FAILED)?;
            file.write_all(format!("{key}\n").as_bytes()).and_then(|_|file.sync_all()).map_err(|_|MARKER_WRITE_FAILED)?;
            Self::sync_dir(&self.dir)?;
        }
        if !self.load_done()?.contains(key){return Err(MARKER_READ_FAILED);}
        Ok(())
    }
}

/// Programs that need admin rights: started through the shell's "runas"
/// (the UAC prompt), and waited for.
#[cfg(windows)]
mod elevated {
    use std::ffi::c_void;
    use std::path::Path;

    // Win32 HANDLE, HWND, HINSTANCE and HKEY all have pointer ABI.
    // Match the kernel32 declarations in launch.rs/vpad_windows.rs.
    type Handle = *mut c_void;

    #[repr(C)]
    struct ShellExecuteInfo {
        size: u32,
        mask: u32,
        hwnd: Handle,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
        inst_app: Handle,
        id_list: *mut c_void,
        class: *const u16,
        hkey_class: Handle,
        hot_key: u32,
        icon_or_monitor: Handle,
        process: Handle,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteExW(info: *mut ShellExecuteInfo) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
        fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_FAILED: u32 = u32::MAX;
    const INFINITE: u32 = u32::MAX;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // Keep the result/ownership logic independent of the OS boundary so
    // tests never run an installer or trigger an elevation prompt.
    fn confirm_shell_process(
        exe: &Path,
        started: Result<Handle, u32>,
        wait: impl FnOnce(Handle) -> Result<u32, u32>,
        exit_code: impl FnOnce(Handle) -> Result<u32, u32>,
        close: impl FnOnce(Handle) -> Result<(), u32>,
    ) -> Result<(), String> {
        // Only a successful ShellExecuteExW with SEE_MASK_NOCLOSEPROCESS
        // grants ownership of hProcess. A failed call's output is not owned.
        let process = started.map_err(|error| format!(
            "couldn't start {} with admin rights (error {error})", exe.display()
        ))?;
        // ShellExecuteExW may succeed without a process handle. Never wait
        // on or close NULL or INVALID_HANDLE_VALUE (the -1 pseudo-handle).
        if process.is_null() || process as usize == usize::MAX {
            return Err("installer process completion could not be confirmed (no valid process handle)".into());
        }

        // Capture the observed completion outcome before closing the handle.
        // A wait failure or unexpected return is not a successful exit and
        // must never be followed by GetExitCodeProcess as if it were.
        let completion = match wait(process) {
            Ok(WAIT_OBJECT_0) => match exit_code(process) {
                Ok(code) if super::installer_exit_ok(Some(code as i32)) => Ok(()),
                Ok(code) => Err(format!("{} exited with code {code}", exe.display())),
                Err(error) => Err(format!(
                    "installer process completion could not be confirmed (GetExitCodeProcess error {error})"
                )),
            },
            Ok(status) => Err(format!(
                "installer process completion could not be confirmed (unexpected wait status 0x{status:08x})"
            )),
            Err(error) => Err(format!(
                "installer process completion could not be confirmed (WaitForSingleObject error {error})"
            )),
        };

        // Exactly one close attempt for every real owned process handle,
        // including wait/get-code failures and installer nonzero exit codes.
        // Keep the primary error if cleanup also fails. No retry or second
        // installer invocation; the caller's existing attempt fence stays.
        match (completion, close(process)) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(format!(
                "installer process handle could not be closed (CloseHandle error {error})"
            )),
            (Err(primary), Err(error)) => Err(format!(
                "{primary}; process handle could not be closed (CloseHandle error {error})"
            )),
        }
    }

    pub fn run_wait(exe: &Path, args: &str, dir: &Path) -> Result<(), String> {
        const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
        const SEE_MASK_NOASYNC: u32 = 0x100;
        const SW_HIDE: i32 = 0;
        let (verb, file, params, d) = (wide("runas"), wide(&exe.to_string_lossy()), wide(args), wide(&dir.to_string_lossy()));
        let mut info = ShellExecuteInfo {
            size: std::mem::size_of::<ShellExecuteInfo>() as u32,
            mask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: std::ptr::null_mut(),
            verb: verb.as_ptr(),
            file: file.as_ptr(),
            params: params.as_ptr(),
            dir: d.as_ptr(),
            show: SW_HIDE,
            inst_app: std::ptr::null_mut(),
            id_list: std::ptr::null_mut(),
            class: std::ptr::null(),
            hkey_class: std::ptr::null_mut(),
            hot_key: 0,
            icon_or_monitor: std::ptr::null_mut(),
            process: std::ptr::null_mut(),
        };
        // SAFETY: the strings outlive the call; info has SHELLEXECUTEINFOW
        // layout. GetLastError is captured on the same thread immediately
        // after failure (including ERROR_CANCELLED=1223), before cleanup.
        let started = if unsafe { ShellExecuteExW(&mut info) } == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(info.process)
        };

        confirm_shell_process(
            exe, started,
            |process| {
                // SAFETY: successful shell call transferred its process
                // handle; confirm_shell_process rejected invalid sentinels.
                let status = unsafe { WaitForSingleObject(process, INFINITE) };
                if status == WAIT_FAILED { Err(unsafe { GetLastError() }) } else { Ok(status) }
            },
            |process| {
                let mut code = 0;
                // SAFETY: same valid owned handle, after WAIT_OBJECT_0.
                if unsafe { GetExitCodeProcess(process, &mut code) } == 0 {
                    Err(unsafe { GetLastError() })
                } else {
                    Ok(code)
                }
            },
            |process| {
                // SAFETY: close only the valid owned hProcess, exactly once.
                if unsafe { CloseHandle(process) } == 0 {
                    Err(unsafe { GetLastError() })
                } else {
                    Ok(())
                }
            },
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;

        #[test]
        fn w52_setup_shell_execute_info_matches_native_pointer_abi() {
            use std::mem::{align_of, offset_of, size_of};
            let pointer = size_of::<Handle>();
            let (expected_size, expected_offsets) = match pointer {
                8 => (112, [0, 4, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 96, 104]),
                4 => (60, [0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56]),
                _ => panic!("unexpected Win32 pointer ABI"),
            };
            assert_eq!(size_of::<ShellExecuteInfo>(), expected_size);
            assert_eq!(align_of::<ShellExecuteInfo>(), align_of::<Handle>());
            assert_eq!([
                offset_of!(ShellExecuteInfo, size),
                offset_of!(ShellExecuteInfo, mask),
                offset_of!(ShellExecuteInfo, hwnd),
                offset_of!(ShellExecuteInfo, verb),
                offset_of!(ShellExecuteInfo, file),
                offset_of!(ShellExecuteInfo, params),
                offset_of!(ShellExecuteInfo, dir),
                offset_of!(ShellExecuteInfo, show),
                offset_of!(ShellExecuteInfo, inst_app),
                offset_of!(ShellExecuteInfo, id_list),
                offset_of!(ShellExecuteInfo, class),
                offset_of!(ShellExecuteInfo, hkey_class),
                offset_of!(ShellExecuteInfo, hot_key),
                offset_of!(ShellExecuteInfo, icon_or_monitor),
                offset_of!(ShellExecuteInfo, process),
            ], expected_offsets);
            // Type check declarations, never invoke them.
            let _: unsafe extern "system" fn(*mut c_void, u32) -> u32 = WaitForSingleObject;
            let _: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 = GetExitCodeProcess;
            let _: unsafe extern "system" fn(*mut c_void) -> i32 = CloseHandle;
        }

        #[test]
        fn w52_setup_launch_failure_or_missing_handle_never_waits_or_closes() {
            let exe = Path::new("synthetic-fixture.exe");
            let simulate = |started| confirm_shell_process(
                exe, started,
                |_| panic!("unowned process must not wait"),
                |_| panic!("unowned process must not read exit"),
                |_| panic!("unowned process must not close"),
            );
            assert!(simulate(Err(1223)).unwrap_err().contains("error 1223"));
            assert!(simulate(Err(5)).unwrap_err().contains("error 5"));
            for process in [std::ptr::null_mut(), usize::MAX as Handle] {
                assert!(simulate(Ok(process)).unwrap_err().contains("no valid process handle"));
            }
        }

        #[test]
        fn w52_setup_owned_process_wait_exit_and_close_observed_once() {
            let exe = Path::new("synthetic-fixture.exe");
            let process = 0x124usize as Handle; // only passed to synthetic callbacks
            let simulate = |wait_result, exit_result, close_result| {
                let calls = RefCell::new(Vec::new());
                let result = confirm_shell_process(
                    exe, Ok(process),
                    |handle| { assert_eq!(handle, process); calls.borrow_mut().push("wait"); wait_result },
                    |handle| { assert_eq!(handle, process); calls.borrow_mut().push("exit"); exit_result },
                    |handle| { assert_eq!(handle, process); calls.borrow_mut().push("close"); close_result },
                );
                (result, calls.into_inner())
            };
            for code in [0, 3010] {
                assert_eq!(simulate(Ok(WAIT_OBJECT_0), Ok(code), Ok(())),
                    (Ok(()), vec!["wait", "exit", "close"]));
            }
            for code in [1, 259, 1641, u32::MAX] {
                let (result, calls) = simulate(Ok(WAIT_OBJECT_0), Ok(code), Ok(()));
                assert!(result.unwrap_err().contains(&format!("exited with code {code}")));
                assert_eq!(calls, ["wait", "exit", "close"]);
            }
            for status in [0x80, 0x102] { // unexpected abandoned/timeout
                let (result, calls) = simulate(Ok(status), Ok(0), Ok(()));
                assert!(result.unwrap_err().contains("unexpected wait status"));
                assert_eq!(calls, ["wait", "close"]);
            }
            let (result, calls) = simulate(Err(6), Ok(0), Err(5));
            let error = result.unwrap_err();
            assert!(error.contains("WaitForSingleObject error 6"));
            assert!(error.contains("CloseHandle error 5"));
            assert_eq!(calls, ["wait", "close"]);

            let (result, calls) = simulate(Ok(WAIT_OBJECT_0), Err(123), Ok(()));
            assert!(result.unwrap_err().contains("GetExitCodeProcess error 123"));
            assert_eq!(calls, ["wait", "exit", "close"]);

            let (result, calls) = simulate(Ok(WAIT_OBJECT_0), Ok(0), Err(6));
            assert!(result.unwrap_err().contains("CloseHandle error 6"));
            assert_eq!(calls, ["wait", "exit", "close"]);

            let (result, calls) = simulate(Ok(WAIT_OBJECT_0), Err(123), Err(6));
            let error = result.unwrap_err();
            assert!(error.contains("GetExitCodeProcess error 123"));
            assert!(error.contains("CloseHandle error 6"));
            assert_eq!(calls, ["wait", "exit", "close"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_plan()->Pending{
        Pending{app:OwnedApp{app_id:42,..Default::default()},install_dir:PathBuf::from("fixture-only"),
            root:PathBuf::from("fixture-only"),steps:vec![Step{label:"fake".into(),key:"fixture|group".into(),
                kind:Kind::Run(vec![(PathBuf::from("fake-1.exe"),String::new()),(PathBuf::from("fake-2.exe"),String::new())]),
                script:PathBuf::from("fixture.vdf"),script_digest:[0;20]}]}
    }

    #[test]
    fn w16_checked_member_and_marker_failures_never_commit_reduced_group(){
        let p=synthetic_plan();
        let partial=execute_checked_with(&p,|_|Ok(()),||Ok(()),|_,_|Ok(()),|_|Ok(()),
            |_|panic!("partial group must not mark complete"),|_,_,index|if index==0{Ok(())}else{Err("fixture".into())},|_,_|{});
        assert_eq!(partial,RunOutcome::PartialFailure{completed:1,reason:MEMBER_FAILED});
        let unconfirmed=execute_checked_with(&p,|_|Ok(()),||Ok(()),|_,_|Ok(()),|_|Ok(()),
            |_|Err(MARKER_WRITE_FAILED),|_,_,_|Ok(()),|_,_|{});
        assert_eq!(unconfirmed,RunOutcome::ExecutedUnconfirmed{completed:2,reason:EXECUTED_UNCONFIRMED});
        // Read-only or ENOSPC before the durable start means no member at all.
        let denied=execute_checked_with(&p,|_|Ok(()),||Ok(()),|_,_|Ok(()),|_|Err(MARKER_WRITE_FAILED),
            |_|panic!("no marker after refused start"),|_,_,_|panic!("no execution before durable start"),|_,_|{});
        assert_eq!(denied,RunOutcome::Rejected(MARKER_WRITE_FAILED));
        let completed=execute_checked_with(&p,|_|Ok(()),||Ok(()),|_,_|Ok(()),|_|Ok(()),|_|Ok(()),|_,_,_|Ok(()),|_,_|{});
        assert_eq!(completed,RunOutcome::Completed);
        assert!(unconfirmed.into_result().is_err());
    }

    #[test]
    fn w16_attempt_fence_survives_new_store_and_done_readback(){
        let sandbox=tempfile::tempdir().unwrap();
        let store=MarkerStore{dir:sandbox.path().join("markers")};
        let key="fixture|script|group";
        store.begin(key).unwrap();
        let restarted=MarkerStore{dir:store.dir.clone()};
        assert_eq!(restarted.require_unstarted(key),Err(PREVIOUS_UNCONFIRMED));
        assert!(restarted.begin(key).is_err());
        assert!(!restarted.load_done().unwrap().contains(key));
        // Only after all simulated members succeeded can the persistent marker
        // be written and read back; an unresolved fence remains on disk.
        restarted.finish(key).unwrap();
        assert!(MarkerStore{dir:store.dir.clone()}.load_done().unwrap().contains(key));
        assert!(restarted.begin(key).is_err());
        let unknown="fixture|second";
        restarted.begin(unknown).unwrap();
        assert!(MarkerStore{dir:store.dir.clone()}.require_unstarted(unknown).is_err());
    }

    #[test]
    fn w16_malformed_script_and_missing_or_gap_member_refuse_whole_plan(){
        let sandbox=tempfile::tempdir().unwrap();
        let root=std::fs::canonicalize(sandbox.path()).unwrap();
        let script=root.join("installscript.vdf");
        let app=OwnedApp{app_id:42,..Default::default()};
        std::fs::write(&script,"\"InstallScript\" {").unwrap();
        assert!(find_checked(&app,&root).is_err());
        std::fs::write(root.join("first.exe"),b"fixture not executable").unwrap();
        for text in [
            r#""InstallScript" {"Run Process" {"Demo" {"Process 1" "%INSTALLDIR%/first.exe" "Process 2" "%INSTALLDIR%/missing.exe"}}}"#,
            r#""InstallScript" {"Run Process" {"Demo" {"Process 1" "%INSTALLDIR%/first.exe" "Process 3" "%INSTALLDIR%/first.exe"}}}"#,
            r#""InstallScript" {"Run Process" {"Demo" {"Process 1" "%INSTALLDIR%/first.exe" "Command 2" "orphan"}}}"#,
            r#""InstallScript" {"Registry" {"HKEY_LOCAL_MACHINE\\Software\\Demo" {"dword" {"Bad" "not-a-dword"}}}}"#,
        ]{
            std::fs::write(&script,text).unwrap();
            let doc=parse_script(text).unwrap();
            let markers=MarkerStore{dir:root.join("synthetic-markers")};
            assert!(plan_checked(doc.obj("installscript").unwrap(),&script,text,&root,"fixture",&app,
                &BTreeSet::new(),&markers,|_,_|panic!("must validate before HasRunKey")).is_err());
        }
    }


    #[test]
    fn w114_private_qa_scope_and_declared_script_fail_closed_without_probing() {
        let absent=Path::new("not-an-installed-game");
        let root=if cfg!(windows) {PathBuf::from(r"C:\synthetic-qa-scope")} else {PathBuf::from("/synthetic-qa-scope")};
        let mut app=OwnedApp {app_id:12345,install_script:Some("required.vdf".to_owned()),..Default::default()};
        // In ordinary mode the existence of an install script or absent path
        // cannot change the old path: the old pending logic remains in charge.
        assert_eq!(qa_play_check_scope(false,Ok(None),&app,absent),Ok(()));
        assert_eq!(qa_play_check_scope(true,Ok(None),&app,absent),Err(QA_SCRIPT_SCOPE.to_owned()));
        assert_eq!(qa_play_check_scope(false,Ok(Some(root.clone())),&app,absent),Err(QA_SCRIPT_SCOPE.to_owned()));
        assert_eq!(qa_play_check_scope(true,Err(std::io::ErrorKind::PermissionDenied.into()),&app,absent),Err(QA_SCRIPT_SCOPE.to_owned()));
        assert_eq!(qa_play_check_scope(true,Ok(Some(PathBuf::from("relative"))),&app,absent),Err(QA_SCRIPT_SCOPE.to_owned()));
        for declared in ["required.vdf","","../unknown","missing/file.vdf"] {
            app.install_script=Some(declared.into());
            assert_eq!(qa_play_check_scope(true,Ok(Some(root.clone())),&app,absent),Err(QA_SCRIPT_PRESENT.to_owned()));
        }
        app.app_id=0;
        assert_eq!(qa_play_check_scope(true,Ok(Some(root)),&app,absent),Err(QA_SCRIPT_SCOPE.to_owned()));
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w114_private_qa_script_discovery_scans_all_vdfs_without_side_effects() {
        let fixture=tempfile::tempdir().unwrap();
        let dir=std::fs::canonicalize(fixture.path()).unwrap();
        let nested=dir.join("a/b/c/d/e");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.join("game.bin"),b"synthetic, not a program").unwrap();
        let ordinary=br#""settings" { "language" "english" }"#;
        std::fs::write(nested.join("settings.VDF"),ordinary).unwrap();
        let app=OwnedApp {app_id:12345,..Default::default()};
        let private=dir.join("not-created-scope");
        assert_eq!(qa_play_check_scope(true,Ok(Some(private.clone())),&app,&dir),Ok(()));
        assert!(!private.exists()); // the detector neither creates a prefix nor completion markers
        assert_eq!(std::fs::read(nested.join("settings.VDF")).unwrap(),ordinary);
        let late=format!("// {}\n\"InStAlLsCrIpT\" {{}}", "x".repeat(512));
        std::fs::write(nested.join("other.vdf"),late).unwrap();
        assert_eq!(qa_play_check_scope(true,Ok(Some(private)),&app,&dir),Err(QA_SCRIPT_PRESENT.to_owned()));
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w114_private_qa_discovery_rejects_script_dirs_links_unknown_vdf_and_bounds() {
        use std::os::unix::fs::symlink;
        let fixture=tempfile::tempdir().unwrap();
        let dir=std::fs::canonicalize(fixture.path()).unwrap();
        let named=dir.join("named"); std::fs::create_dir_all(named.join("Install_Script.VdF")).unwrap();
        assert_eq!(qa_script_discovery::check(&named),Err(QA_SCRIPT_PRESENT.to_owned()));
        let vd=dir.join("vdf-dir"); std::fs::create_dir_all(vd.join("ordinary.VDF")).unwrap();
        assert_eq!(qa_script_discovery::check(&vd),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        let outside=dir.join("other-fixture"); std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("not-script.vdf"),br#""settings" {}"#).unwrap();
        let linked=dir.join("linked"); std::fs::create_dir(&linked).unwrap();
        symlink(&outside,linked.join("ordinary-directory")).unwrap();
        assert_eq!(qa_script_discovery::check(&linked),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        let dangling=dir.join("dangling"); std::fs::create_dir(&dangling).unwrap();
        symlink(dir.join("missing"),dangling.join("ordinary.vdf")).unwrap();
        assert_eq!(qa_script_discovery::check(&dangling),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        let alias=dir.join("root-alias"); symlink(&outside,&alias).unwrap();
        assert_eq!(qa_script_discovery::check(&alias),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        let malformed=dir.join("malformed"); std::fs::create_dir(&malformed).unwrap();
        std::fs::write(malformed.join("unknown.vdf"),[0xff,0x00]).unwrap();
        assert_eq!(qa_script_discovery::check(&malformed),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        let too_big=dir.join("oversized"); std::fs::create_dir(&too_big).unwrap();
        let file=std::fs::File::create(too_big.join("unknown.vdf")).unwrap(); file.set_len(3*1024*1024).unwrap();
        assert_eq!(qa_script_discovery::check(&too_big),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        assert_eq!(qa_script_discovery::check(&dir.join("missing-installation")),Err(QA_SCRIPT_UNKNOWN.to_owned()));
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w114_private_qa_vdf_uncertainty_is_not_a_negative_proof() {
        for unknown in [b"".as_slice(),b"\"broken\" {",b"#base \"elsewhere.vdf\"",b"\"settings\" {} [unfinished",b"\"settings\" {\"x\" \"\0\"}"] {
            assert_eq!(qa_script_discovery::inspect_text(unknown),Err(QA_SCRIPT_UNKNOWN.to_owned()));
        }
        assert_eq!(qa_script_discovery::inspect_text(b"// comment\n\"INSTALLSCRIPT\" {}"),Err(QA_SCRIPT_PRESENT.to_owned()));
        assert_eq!(qa_script_discovery::inspect_text(b"\"settings\" {\"name\" \"ok\"}"),Ok(()));
    }

    #[test]
    fn expands_and_maps_install_dir() {
        let profile = crate::store::test_profile_root();
        let fixture = tempfile::Builder::new()
            .prefix("installscript-paths-")
            .tempdir_in(profile)
            .unwrap();
        let dir = fixture.path();
        assert_eq!(dir.parent(), Some(profile));
        let eac = dir.join("EasyAntiCheat").join("EasyAntiCheat_EOS_Setup.exe");
        std::fs::create_dir_all(eac.parent().unwrap()).unwrap();
        std::fs::write(&eac, b"ok").unwrap();
        let v = Vars::new(dir);
        let win = v.expand("%INSTALLDIR%\\EasyAntiCheat\\EasyAntiCheat_EOS_Setup.exe");
        assert_eq!(v.real_path(&win), Some(std::fs::canonicalize(&eac).unwrap()));
        assert_eq!(v.expand("%installdir%"), Vars::win_path(dir));
        // Reject traversal and arbitrary external executables.
        assert_eq!(v.real_path(&v.expand("%INSTALLDIR%\\..\\escape.exe")), None);
        assert_eq!(v.real_path("C:\\Windows\\System32\\cmd.exe"), None);
    }

    #[test]
    fn reg_file_rejects_disallowed_keys_and_newline_injection() {
        let kv = vdf::parse(
            r#""installscript" { "Registry" { "HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Run" { "string" { "Evil" "calc.exe" } } "HKEY_LOCAL_MACHINE\\Software\\Game" { "string" { "Good" "ok" } } } }"#,
        )
        .unwrap();
        let v = Vars::new(Path::new("/g"));
        let text = reg_file(kv.path(&["installscript", "registry"]).unwrap(), &v);
        assert!(!text.contains("CurrentVersion\\Run"));
        assert!(text.contains("[HKEY_LOCAL_MACHINE\\Software\\Game]"));
        assert!(!is_safe_reg_key("HKEY_LOCAL_MACHINE\\Software\\Game]\r\n[HKEY_LOCAL_MACHINE\\Bad"));
    }

    #[test]
    fn reg_file_from_script() {
        let kv = vdf::parse(
            r#""installscript" { "Registry" { "HKEY_LOCAL_MACHINE\\Software\\Game" { "string" { "InstallPath" "%INSTALLDIR%" } "dword" { "Version" "3" } "english" { "string" { "Language" "english" } } } } }"#,
        )
        .unwrap();
        let v = Vars::new(Path::new("/g"));
        let text = reg_file(kv.path(&["installscript", "registry"]).unwrap(), &v);
        assert!(text.contains("[HKEY_LOCAL_MACHINE\\Software\\Game]"));
        assert!(text.contains("\"Version\"=dword:00000003"));
        assert!(text.contains("\"Language\"=\"english\""));
        assert!(text.contains(&format!("\"InstallPath\"=\"{}\"", esc(&Vars::win_path(Path::new("/g"))))));
    }

    #[test]
    fn skips_32_bit_only_steps_and_finds_has_run() {
        let kv = vdf::parse(r#""a" { "Requirement_OS" { "Is64BitWindows" "0" } }"#).unwrap();
        assert!(!os_ok(kv.obj("a").unwrap()));
        #[cfg(not(windows))]
        {
            let reg = "[Software\\\\Wow6432Node\\\\Valve\\\\Steam\\\\Apps\\\\1304930] 1700000000\n\"EasyAntiCheat\"=dword:00000001\n";
            assert_eq!(reg_text_dword(reg, "Software\\Wow6432Node\\Valve\\Steam\\Apps\\1304930", "EasyAntiCheat"), Some(1));
        }
    }
}
