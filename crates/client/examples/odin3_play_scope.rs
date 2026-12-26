//! W121 synthetic Cloud+Play scope witness. This is NOT a game launcher.
//! Only the product Scope may create entries, after independently checking
//! the strict observation service and the fixed, pre-seeded private tmpfs.

type Check<T> = Result<T, &'static str>;
const SESSION: &str = "agy-qa-play-scope";
const BASE: &str = "/tmp/agy-qa-play-scope";
const SEED: &str = "/tmp/agy-qa-play-scope/qa-app.ron";
const CLOUD: &str = "/tmp/agy-qa-play-scope/cloud";
const STATE: &str = "/tmp/agy-qa-play-scope/state.json";
const CHILDREN: [&str; 12] = [
    "compatdata", "client-source", "client-shim", "client-data",
    "home", "config", "cache", "data", "state", "tmp", "shadercache", "installscript",
];
const LIMIT: usize = 384;

fn require(ok: bool, stage: &'static str) -> Check<()> {
    if ok { Ok(()) } else { Err(stage) }
}

fn decimal(s: &str, allow_zero: bool) -> Check<u64> {
    require(!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
        && (s.len() == 1 || !s.starts_with('0')), "number")?;
    let n = s.parse::<u64>().map_err(|_| "number")?;
    require(allow_zero || n != 0, "number")?;
    Ok(n)
}
fn hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && s.bytes().any(|b| b != b'0')
}
fn boot_uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i,b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' }
        else { b.is_ascii_digit() || (b'a'..=b'f').contains(&b) }
    })
}
fn fields(line: &[u8]) -> Check<Vec<&str>> {
    require(line.len() <= LIMIT && line.last() == Some(&b'\n'), "line")?;
    let body = &line[..line.len()-1];
    require(!body.is_empty() && body.iter().all(|&b| (b' '..=b'~').contains(&b)), "line")?;
    let f: Vec<_> = std::str::from_utf8(body).map_err(|_| "line")?.split(' ').collect();
    require(f.iter().all(|v| !v.is_empty()), "line")?;
    Ok(f)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dev(u32, u32);
fn device(s: &str) -> Check<Dev> {
    let (a,b) = s.split_once(':').ok_or("device")?;
    Ok(Dev(decimal(a,true)?.try_into().map_err(|_|"device")?,
           decimal(b,true)?.try_into().map_err(|_|"device")?))
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hello {
    nonce: String,
    invocation: String,
    pid: u32,
    ticks: u64,
    boot: String,
    host_user: u64,
    host_mnt: u64,
    host_net: u64,
    host_tmp: Dev,
    tmp: Dev,
    mount: u64,
}
fn hello(line: &[u8]) -> Check<Hello> {
    let f = fields(line)?;
    require(f.len() == 12 && f[0] == "SCOPE1" && hex32(f[1]) && hex32(f[2])
        && f[1] != f[2] && boot_uuid(f[5]), "hello")?;
    let pid = u32::try_from(decimal(f[3],false)?).map_err(|_| "parent")?;
    let host_tmp = device(f[9])?;
    let tmp = device(f[10])?;
    require(pid > 1 && host_tmp.0 == 0 && tmp.0 == 0 && host_tmp.1 != 0
        && tmp.1 != 0 && host_tmp != tmp, "host_tmp")?;
    Ok(Hello { nonce:f[1].into(), invocation:f[2].into(), pid, ticks:decimal(f[4],false)?,
        boot:f[5].into(), host_user:decimal(f[6],false)?, host_mnt:decimal(f[7],false)?,
        host_net:decimal(f[8],false)?, host_tmp, tmp, mount:decimal(f[11],false)? })
}
fn ack(line: &[u8], h: &Hello) -> Check<()> {
    let f = fields(line)?;
    require(f.len() == 2 && f[0] == "ACK1" && f[1] == h.nonce, "ack")
}
fn time_left(elapsed: std::time::Duration) -> Check<std::time::Duration> {
    let left = std::time::Duration::from_secs(5).checked_sub(elapsed).ok_or("timeout")?;
    require(!left.is_zero(), "timeout")?;
    Ok(left)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ns { user:u64, mnt:u64, net:u64 }
fn bound_ns(h: &Hello, child: Ns, parent: Ns) -> Check<()> {
    require(child == parent && child.user == h.host_user && child.mnt != h.host_mnt
        && child.net != h.host_net && child.mnt != 0 && child.net != 0, "ns")
}
fn unit_name(s: &str) -> bool {
    let Some(inner) = s.strip_prefix("0::/system.slice/agy-qa-play-scope-")
        .and_then(|x|x.strip_suffix(".service\n")) else { return false };
    inner.len() == 16 && inner.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn python_exe(s: &str) -> bool {
    let Some(name) = s.strip_prefix("/usr/bin/") else { return false };
    name == "python3" || name.strip_prefix("python3.").is_some_and(|n|
        !n.is_empty() && n.bytes().all(|b|b.is_ascii_digit()))
}
fn status_field<'a>(raw:&'a str, key:&str) -> Check<&'a str> {
    let mut it = raw.lines().filter_map(|line| {
        let (k,v) = line.split_once(':')?;
        (k == key).then_some(v.trim())
    });
    let value = it.next().ok_or("status")?;
    require(it.next().is_none(), "status")?;
    Ok(value)
}
fn status(raw: &str, parent: u32) -> Check<()> {
    require(status_field(raw,"PPid")? == parent.to_string(), "parent")?;
    for key in ["Uid","Gid"] {
        require(status_field(raw,key)?.split_whitespace().eq(["1000";4]), "subject")?;
    }
    require(status_field(raw,"NoNewPrivs")? == "1" && status_field(raw,"Umask")? == "0077", "policy")?;
    for key in ["CapInh","CapPrm","CapEff","CapBnd","CapAmb"] {
        let cap = status_field(raw,key)?;
        require(!cap.is_empty() && cap.len() <= 16 && cap.bytes().all(|b| b == b'0'), "caps")?;
    }
    Ok(())
}
fn complete_map(raw:&str) -> bool {
    raw.split_whitespace().eq(["0","0","4294967295"])
}
fn lo_only(raw:&str) -> bool {
    let mut lines = raw.lines();
    if lines.next().is_none() || lines.next().is_none() { return false; }
    let Some(row) = lines.next() else {return false};
    row.split_once(':').is_some_and(|(name,_)|name.trim()=="lo") && lines.next().is_none()
}

#[derive(Debug)]
struct Mount {
    id:u64, dev:Dev, root:String, point:String, opts:Vec<String>,
    optional:Vec<String>, fs:String, superopts:Vec<String>,
}
fn path_field(s:&str)->Check<String> {
    let b=s.as_bytes();
    let mut out=Vec::with_capacity(b.len());
    let mut i=0;
    while i<b.len() {
        match b[i] {
            b'\\' => {
                let esc=b.get(i+1..i+4).ok_or("mount_path")?;
                out.push(match esc { b"040"=>b' ', b"011"=>b'\t', b"012"=>b'\n', b"134"=>b'\\', _=>return Err("mount_path") });
                i+=4;
            }
            c if c!=0 => {out.push(c);i+=1;}
            _=>return Err("mount_path"),
        }
    }
    let path=String::from_utf8(out).map_err(|_|"mount_path")?;
    require(path.starts_with('/'),"mount_path")?;
    Ok(path)
}
fn parse_mounts(raw:&str)->Check<Vec<Mount>> {
    let mut ids=std::collections::BTreeSet::new();
    let mut rows=Vec::new();
    for line in raw.lines() {
        let (a,b)=line.split_once(" - ").ok_or("mount_format")?;
        let a:Vec<_>=a.split_whitespace().collect();
        let b:Vec<_>=b.split_whitespace().collect();
        require(a.len()>=6 && b.len()==3,"mount_format")?;
        let id=decimal(a[0],false)?;
        require(ids.insert(id) && decimal(a[1],false)?!=0,"mount_id")?;
        let opts:Vec<String>=a[5].split(',').map(str::to_owned).collect();
        require(opts.iter().filter(|s|s.as_str()=="ro" || s.as_str()=="rw").count()==1,"mount_mode")?;
        rows.push(Mount{id,dev:device(a[2])?,root:path_field(a[3])?,point:path_field(a[4])?,opts,
            optional:a[6..].iter().map(|s|(*s).to_owned()).collect(),fs:b[0].into(),
            superopts:b[2].split(',').map(str::to_owned).collect()});
    }
    require(!rows.is_empty(),"mount_format")?;
    Ok(rows)
}
fn contains_all(v:&[String], want:&[&str]) -> bool { want.iter().all(|x|v.iter().any(|s|s.as_str()==*x)) }
fn verify_mounts(raw:&str,h:&Hello)->Check<()> {
    let rows=parse_mounts(raw)?;
    require(!rows.iter().any(|r|r.point.starts_with("/tmp/")),"nested")?;
    for point in ["/var/home","/var/home/armada","/run/media/armada/EG8Y7"] {
        require(rows.iter().any(|r|r.point==point && contains_all(&r.opts,&["ro"])), "ro_policy")?;
    }
    let mut candidates=rows.iter().filter(|r|r.point=="/tmp" && r.dev!=h.host_tmp);
    let r=candidates.next().ok_or("tmp_mount")?;
    require(candidates.next().is_none() && r.id==h.mount && r.dev==h.tmp
        && r.root=="/" && r.fs=="tmpfs" && rows.iter().filter(|a|a.dev==r.dev).count()==1, "tmp_mount")?;
    require(contains_all(&r.opts,&["rw","nosuid","nodev","noexec"])
        && !contains_all(&r.opts,&["ro"])
        && !r.optional.iter().any(|s|s.starts_with("shared:"))
        && contains_all(&r.superopts,&["rw","size=8192k","nr_inodes=64"])
        && !contains_all(&r.superopts,&["ro"]), "tmp_flags")?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pin {
    dev:Dev, ino:u64, mount:u64, uid:u32, gid:u32, mode:u32, nlink:u64, size:u64, kind:u32,
}
const DIRECTORY:u32=0o040000;
const REGULAR:u32=0o100000;
fn check_pin(p:Pin,h:&Hello,seed:bool)->Check<()> {
    require(p.dev==h.tmp && p.mount==h.mount && p.ino!=0 && p.uid==1000 && p.gid==1000, "pin")?;
    if seed { require(p.kind==REGULAR && p.mode==0o600 && p.nlink==1 && p.size==3,"seed") }
    else { require(p.kind==DIRECTORY && p.mode==0o700,"directory") }
}
fn exact_names(mut got:Vec<String>,expect:&[&str])->Check<()> {
    got.sort_unstable();
    let mut expected=expect.to_vec();
    expected.sort_unstable();
    require(got.iter().map(String::as_str).eq(expected),"entries")
}
fn marker_bytes(bytes:&[u8])->Check<()> {require(bytes==b"{}\n","seed_data")}
fn lock_result(held:bool,acquired:bool,would_block:bool)->Check<()> {
    require(if held {!acquired && would_block}else{acquired && !would_block},"lock")
}
fn check_pipe_pair(child:(u64,u64),parent:(u64,u64),opposite:bool)->Check<()> {
    require(child==parent && opposite,"pipe_pair")
}

type PipeId=(u64,u64);
type Pipes=[PipeId;3];
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum PipeMode {Read,Write,Other}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct PipeEnd {id:PipeId,mode:PipeMode,anonymous:bool}
fn child_pipes(ends:[PipeEnd;3])->Check<Pipes> {
    let ids=ends.map(|e|e.id);
    require(ids[0]!=ids[1] && ids[1]!=ids[2] && ids[0]!=ids[2]
        && ends.iter().all(|e|e.anonymous && e.id.1!=0)
        && ends.map(|e|e.mode)==[PipeMode::Read,PipeMode::Write,PipeMode::Write],"pipe_modes")?;
    Ok(ids)
}
fn parent_triplet(pipes:Pipes,ends:&[PipeEnd],input_closed:bool)->Check<()> {
    // Before HELD1 the parent owns exactly W/R/R. After the final ACK and
    // observed stdin EOF it must own no end of that pipe, and still exactly R/R.
    // Count every same-inode endpoint, not just correctly oriented matches.
    require(pipes[0]!=pipes[1] && pipes[1]!=pipes[2] && pipes[0]!=pipes[2],"pipe_pair")?;
    let modes=[PipeMode::Write,PipeMode::Read,PipeMode::Read];
    let want=[!input_closed,true,true];
    let mut seen=[false;3];
    for end in ends {
        let Some(which)=pipes.iter().position(|id|*id==end.id) else {continue};
        check_pipe_pair(pipes[which],end.id,end.anonymous && end.mode==modes[which])?;
        require(want[which] && !seen[which],"pipe_pair")?;
        seen[which]=true;
    }
    require(seen==want,"pipe_pair")
}

fn poll_result(one:bool,requested:bool,hup:bool,bad:bool,eof_ok:bool)->Check<()> {
    require(one && !bad && (eof_ok || !hup) && (requested || (eof_ok && hup)),"pipe_wait")
}
fn wire_line(ack_phase:bool,mut next:impl FnMut()->Check<Option<u8>>)->Check<Vec<u8>> {
    let mut out=Vec::with_capacity(LIMIT);
    while out.len()<LIMIT {
        let byte=next()?.ok_or("pipe_read")?;
        out.push(byte);
        if byte==b'\n' {
            // Merely seeing HUP cannot admit the final ACK. Drain an actual
            // zero-byte read after the complete line, rejecting any extra byte.
            if ack_phase {require(next()?.is_none(),"ack_eof")?;}
            return Ok(out);
        }
    }
    Err("line_limit")
}

#[cfg(all(target_os="linux",target_arch="aarch64",not(test)))]
mod live {
    use super::*;
    use std::{ffi::{CString,OsStr}, fs::{self,File,OpenOptions}, io::{self,Read},
        os::fd::{AsRawFd,FromRawFd,RawFd},
        os::unix::fs::{FileExt,FileTypeExt,MetadataExt,OpenOptionsExt},
        path::{Path,PathBuf}, time::Instant};

    // No user-provided path. This budget only opens the fixed /proc metadata
    // names assembled with our PID or the already-bound direct parent's PID.
    struct Budget { start:Instant, remaining:usize }
    impl Budget {
        fn new()->Self {Self{start:Instant::now(),remaining:4<<20}}
        fn check(&self)->Check<()> {time_left(self.start.elapsed()).map(|_|())}
        fn read(&mut self, path:&Path, max:usize)->Check<String> {
            let mut file=File::open(path).map_err(|_|"proc_open")?;
            let mut out=Vec::new();
            loop {
                self.check()?;
                require(out.len()<=max && self.remaining!=0, "proc_budget")?;
                let mut buf=[0_u8;4096];
                let cap=buf.len().min(self.remaining).min(max+1-out.len());
                let n=match file.read(&mut buf[..cap]) {
                    Ok(n)=>n,Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
                    Err(_)=>return Err("proc_read"),
                };
                if n==0 { break }
                self.remaining-=n;
                out.extend_from_slice(&buf[..n]);
            }
            require(!out.is_empty() && out.len()<=max,"proc_size")?;
            String::from_utf8(out).map_err(|_|"proc_format")
        }
        fn fixed(&mut self,path:&str,max:usize)->Check<String> {self.read(Path::new(path),max)}
        fn pid(&mut self,pid:u32,key:&str,max:usize)->Check<String> {
            self.read(&PathBuf::from(format!("/proc/{pid}/{key}")),max)
        }
        fn wait(&self,fd:RawFd,events:i16,eof_ok:bool)->Check<()> {
            loop {
                let left=time_left(self.start.elapsed())?;
                let ms=(left.as_micros().div_ceil(1000)).max(1) as i32;
                let mut p=libc::pollfd{fd,events,revents:0};
                // SAFETY: poll has one live, initialized stack entry.
                let rc=unsafe{libc::poll(&mut p,1,ms)};
                if rc<0 && io::Error::last_os_error().kind()==io::ErrorKind::Interrupted {continue}
                poll_result(rc==1,p.revents&events!=0,p.revents&libc::POLLHUP!=0,
                    p.revents&(libc::POLLERR|libc::POLLNVAL)!=0,eof_ok)?;
                return self.check();
            }
        }
        fn quiet_input(&self)->Check<()> {
            self.check()?;
            let mut p=libc::pollfd{fd:0,events:libc::POLLIN,revents:0};
            // SAFETY: one stack pollfd, zero-time probe; no I/O or modification.
            require(unsafe{libc::poll(&mut p,1,0)}==0,"extra_input")
        }
        fn line(&self,ack_phase:bool)->Check<Vec<u8>> {
            let out=wire_line(ack_phase,||loop {
                // Retain the original absolute budget across reads and EINTR.
                self.wait(0,libc::POLLIN,ack_phase)?;
                let mut byte=0_u8;
                // SAFETY: exactly one byte into an initialized stack byte.
                let n=unsafe{libc::read(0,(&mut byte as *mut u8).cast(),1)};
                if n<0 && io::Error::last_os_error().kind()==io::ErrorKind::Interrupted {continue}
                require(n==0 || n==1,"pipe_read")?;
                return Ok((n==1).then_some(byte));
            })?;
            if !ack_phase {self.quiet_input()?;}
            Ok(out)
        }
        fn emit(&self,fd:RawFd,text:&str)->Check<()> {
            let mut bytes=text.as_bytes();
            require(bytes.len()<=LIMIT,"emit_len")?;
            while !bytes.is_empty() {
                self.wait(fd,libc::POLLOUT,false)?;
                // SAFETY: slice is valid until synchronous write completes. The
                // message does not exceed PIPE_BUF; no buffered stdout is used.
                let n=unsafe{libc::write(fd,bytes.as_ptr().cast(),bytes.len())};
                if n<0 && io::Error::last_os_error().kind()==io::ErrorKind::Interrupted {continue}
                require(n>0 && n as usize<=bytes.len(),"pipe_write")?;
                bytes=&bytes[n as usize..];
            }
            self.check()
        }
    }
    fn env(h:&Hello)->Check<()> {
        let mut seen=0_u8;
        for (k,v) in std::env::vars_os() {
            let (i,expected)=match k.to_str() {
                Some("INVOCATION_ID")=>(1,h.invocation.as_str()),
                Some("AURORA_ODIN_SESSION")=>(2,"1"),
                Some("AURORA_QA_STATE_FILE")=>(4,STATE),
                Some("AURORA_PERSISTENCE_PATH")=>(8,SEED),
                _=>return Err("environment"),
            };
            require(seen&i==0 && v==OsStr::new(expected),"environment")?;
            seen|=i;
        }
        require(seen==15,"environment")
    }
    fn inode(path:PathBuf)->Check<u64> {Ok(fs::metadata(path).map_err(|_|"ns")?.ino())}
    fn ns(pid:u32)->Check<Ns> {
        let p=|n:&str|PathBuf::from(format!("/proc/{pid}/ns/{n}"));
        Ok(Ns{user:inode(p("user"))?,mnt:inode(p("mnt"))?,net:inode(p("net"))?})
    }
    fn ticks(raw:&str)->Check<u64> {
        let (_,rest)=raw.rsplit_once(')').ok_or("ticks")?;
        decimal(rest.split_whitespace().nth(19).ok_or("ticks")?,false)
    }
    fn proc_path(pid:u32,name:&str)->PathBuf {PathBuf::from(format!("/proc/{pid}/{name}"))}
    fn identities(b:&mut Budget,h:&Hello)->Check<()> {
        // SAFETY: get*id and getppid have no arguments and no side effects.
        let (uid,euid,gid,egid,parent)=unsafe{(libc::getuid(),libc::geteuid(),libc::getgid(),libc::getegid(),libc::getppid())};
        require([uid,euid,gid,egid]==[1000;4] && parent as u32==h.pid,"subject")?;
        require(std::env::current_dir().map_err(|_|"cwd")?==Path::new("/"),"cwd")?;
        env(h)?;
        let child=std::process::id();
        status(&b.pid(child,"status",65536)?,h.pid)?;
        status(&b.pid(h.pid,"status",65536)?,1)?;
        for pid in [child,h.pid] {
            require(complete_map(&b.pid(pid,"uid_map",4096)?) && complete_map(&b.pid(pid,"gid_map",4096)?), "maps")?;
        }
        require(ticks(&b.pid(h.pid,"stat",4096)?)?==h.ticks,"ticks")?;
        let exe=fs::read_link(proc_path(h.pid,"exe")).map_err(|_|"parent_exe")?;
        require(exe.to_str().is_some_and(python_exe),"parent_exe")?;
        let cgroup=b.pid(child,"cgroup",4096)?;
        require(unit_name(&cgroup) && cgroup==b.pid(h.pid,"cgroup",4096)?,"unit")?;
        bound_ns(h,ns(child)?,ns(h.pid)?)?;
        require(lo_only(&b.fixed("/proc/self/net/dev",65536)?),"network")?;
        let boot=b.fixed("/proc/sys/kernel/random/boot_id",64)?;
        require(boot.strip_suffix('\n')==Some(h.boot.as_str()),"boot")?;
        b.check()
    }
    fn flags(b:&mut Budget,pid:u32,fd:u32)->Check<PipeMode> {
        let info=b.pid(pid,&format!("fdinfo/{fd}"),4096)?;
        let s=status_field(&info,"flags")?;
        let n=u32::from_str_radix(s,8).map_err(|_|"fd_flags")?;
        // Parent and child ends are distinct open file descriptions. Status
        // flags (e.g. O_NONBLOCK) and close-on-exec do not change the direction.
        Ok(match n as i32 & libc::O_ACCMODE {
            libc::O_RDONLY=>PipeMode::Read,libc::O_WRONLY=>PipeMode::Write,_=>PipeMode::Other,
        })
    }
    fn pipe(b:&mut Budget,pid:u32,n:u32)->Check<PipeEnd> {
        let path=proc_path(pid,&format!("fd/{n}"));
        let m=fs::metadata(&path).map_err(|_|"pipe_stat")?;
        require(m.file_type().is_fifo() && m.ino()!=0,"pipe_kind")?;
        let link=fs::read_link(&path).map_err(|_|"pipe_link")?;
        let anonymous=link==Path::new(&format!("pipe:[{}]",m.ino()));
        require(anonymous,"pipe_link")?;
        let mode=flags(b,pid,n)?;
        // Recheck the same anonymous inode after observing fdinfo. This is
        // not a new open of the peer's pipe and detects an FD replacement.
        let again=fs::metadata(&path).map_err(|_|"pipe_stat")?;
        require(again.file_type().is_fifo() && (again.dev(),again.ino())==(m.dev(),m.ino())
            && fs::read_link(path).map_err(|_|"pipe_link")?==link,"pipe_changed")?;
        Ok(PipeEnd{id:(m.dev(),m.ino()),mode,anonymous})
    }
    fn pipe_binding(b:&mut Budget,h:&Hello)->Check<Pipes> {
        let child=std::process::id();
        let pipes=child_pipes([pipe(b,child,0)?,pipe(b,child,1)?,pipe(b,child,2)?])?;
        let listing=proc_path(child,"fd");
        let mut enum_fd=0;
        for item in fs::read_dir(&listing).map_err(|_|"fds")? {
            let item=item.map_err(|_|"fds")?;
            let n=decimal(item.file_name().to_str().ok_or("fds")?,true)?;
            if n>2 {
                require(fs::read_link(item.path()).map_err(|_|"fds")?==listing,"extra_fd")?;
                enum_fd+=1;
            }
        }
        require(enum_fd==1,"extra_fd")?;
        parent_pairs(b,h,pipes,false)?;
        Ok(pipes)
    }
    fn parent_pairs(b:&mut Budget,h:&Hello,pipes:Pipes,input_closed:bool)->Check<()> {
        let child=std::process::id();
        require(child_pipes([pipe(b,child,0)?,pipe(b,child,1)?,pipe(b,child,2)?])?==pipes,"pipe_modes")?;
        let mut matched=Vec::with_capacity(3);
        for (idx,item) in fs::read_dir(proc_path(h.pid,"fd")).map_err(|_|"parent_fds")?.enumerate() {
            b.check()?;
            require(idx<256,"parent_fds")?;
            let i=item.map_err(|_|"parent_fds")?;
            let n=u32::try_from(decimal(i.file_name().to_str().ok_or("parent_fds")?,true)?).map_err(|_|"parent_fds")?;
            // Only stat parent FDs. Never open the files or read their contents;
            // fdinfo is checked only for our own matching anonymous pipes.
            let m=fs::metadata(i.path()).map_err(|_|"parent_fds")?;
            let id=(m.dev(),m.ino());
            if pipes.contains(&id) {
                require(m.file_type().is_fifo(),"pipe_kind")?;
                let end=pipe(b,h.pid,n)?;
                require(end.id==id,"pipe_changed")?;
                matched.push(end);
            }
        }
        parent_triplet(pipes,&matched,input_closed)
    }

    fn vfs(f:&File)->Check<libc::statvfs> {
        let mut info=std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: file is live; read output only on successful fstatvfs.
        require(unsafe {libc::fstatvfs(f.as_raw_fd(),info.as_mut_ptr())}==0,"vfs")?;
        Ok(unsafe{info.assume_init()})
    }
    fn open_root(path:&str)->Check<File> {
        OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY|libc::O_NOFOLLOW|libc::O_CLOEXEC)
            .open(path).map_err(|_|"root_open")
    }
    fn root_ro()->Check<()> {
        require(vfs(&open_root("/")?)?.f_flag & libc::ST_RDONLY!=0,"root_ro")
    }
    fn fd_path(f:&File)->PathBuf {PathBuf::from(format!("/proc/self/fd/{}",f.as_raw_fd()))}
    fn open_child(parent:&File,name:&str,seed:bool)->Check<File> {
        // All name callers pass protocol constants; no creation flag exists here.
        let name=CString::new(name).map_err(|_|"child_open")?;
        let flags=libc::O_NOFOLLOW|libc::O_CLOEXEC|if seed {libc::O_PATH} else {libc::O_RDONLY|libc::O_DIRECTORY};
        // SAFETY: valid parent fd and NUL-terminated fixed component. No mode
        // argument is needed because O_CREAT/O_TMPFILE are never set.
        let fd=unsafe{libc::openat(parent.as_raw_fd(),name.as_ptr(),flags)};
        require(fd>=0,"child_open")?;
        Ok(unsafe{File::from_raw_fd(fd)})
    }
    fn mount_id(b:&mut Budget,f:&File)->Check<u64> {
        let raw=b.fixed(&format!("/proc/self/fdinfo/{}",f.as_raw_fd()),4096)?;
        decimal(status_field(&raw,"mnt_id")?,false)
    }
    fn pin(b:&mut Budget,f:&File,path:&str)->Check<Pin> {
        require(fs::read_link(fd_path(f)).map_err(|_|"fd_path")?==Path::new(path),"fd_path")?;
        let m=f.metadata().map_err(|_|"fd_meta")?;
        let dev=Dev(libc::major(m.dev()),libc::minor(m.dev()));
        Ok(Pin{dev,ino:m.ino(),mount:mount_id(b,f)?,uid:m.uid(),gid:m.gid(),mode:m.mode()&0o7777,
            nlink:m.nlink(),size:m.size(),kind:m.mode()&0o170000})
    }
    fn names(f:&File,expected:&[&str])->Check<()> {
        let mut found=Vec::new();
        for entry in fs::read_dir(fd_path(f)).map_err(|_|"entries")? {
            require(found.len()<expected.len(),"entries")?;
            found.push(entry.map_err(|_|"entries")?.file_name().into_string().map_err(|_|"entries")?);
        }
        exact_names(found,expected)
    }
    fn check_tmp(b:&mut Budget,f:&File,h:&Hello)->Check<Pin> {
        let p=pin(b,f,"/tmp")?;
        require(p.dev==h.tmp && p.mount==h.mount && p.ino==1 && p.uid==0 && p.gid==0
            && p.mode==0o1777 && p.kind==DIRECTORY,"tmp_meta")?;
        let v=vfs(f)?;
        let mask=libc::ST_NOSUID|libc::ST_NODEV|libc::ST_NOEXEC;
        require(v.f_flag & libc::ST_RDONLY==0 && v.f_flag&mask==mask
            && (v.f_frsize as u64).checked_mul(v.f_blocks as u64)==Some(8*1024*1024) && v.f_files==64,"tmp_vfs")?;
        Ok(p)
    }
    fn check_child(b:&mut Budget,h:&Hello,parent:&File,name:&str,path:&str,seed:bool)->Check<(File,Pin)> {
        let f=open_child(parent,name,seed)?;
        let p=pin(b,&f,path)?;
        check_pin(p,h,seed)?;
        Ok((f,p))
    }
    fn seed_bytes(b:&mut Budget,h:&Hello,f:&File,expected:Pin)->Check<()> {
        b.check()?;
        require(pin(b,f,SEED)?==expected,"seed_pin")?;
        check_pin(expected,h,true)?;
        let mut bytes=[0_u8;4];
        let n=f.read_at(&mut bytes,0).map_err(|_|"seed_read")?;
        marker_bytes(&bytes[..n])?;
        require(pin(b,f,SEED)?==expected,"seed_pin")
    }
    fn identity(p:Pin,q:Pin)->bool {
        // Directories may have different link counts/lengths as the real
        // product creates its exact child tree. Their mount, inode, owner,
        // mode and directory type must still refer to the pinned object.
        (p.dev,p.ino,p.mount,p.uid,p.gid,p.mode,p.kind)==(q.dev,q.ino,q.mount,q.uid,q.gid,q.mode,q.kind)
    }
    fn same_child(b:&mut Budget,h:&Hello,parent:&File,name:&str,path:&str,expected:Pin,seed:bool)->Check<File> {
        let (f,p)=check_child(b,h,parent,name,path,seed)?;
        require(if seed{p==expected}else{identity(p,expected)},"pin_changed")?;
        Ok(f)
    }
    fn lock(f:&File,held:bool)->Check<()> {
        // SAFETY: independent directory fd; always non-blocking. Never use dup.
        let rc=unsafe{libc::flock(f.as_raw_fd(),libc::LOCK_EX|libc::LOCK_NB)};
        let acquired=rc==0;
        let blocked=!acquired && io::Error::last_os_error().raw_os_error()==Some(libc::EWOULDBLOCK);
        if acquired {
            require(unsafe{libc::flock(f.as_raw_fd(),libc::LOCK_UN)}==0,"unlock")?;
        }
        lock_result(held,acquired,blocked)
    }
    struct Tree {tmp:File,tmp_pin:Pin,session:File,session_pin:Pin,cloud:File,cloud_pin:Pin,seed:File,seed_pin:Pin}
    impl Tree {
        fn open(b:&mut Budget,h:&Hello)->Check<Self> {
            let tmp=open_root("/tmp")?;
            let tmp_pin=check_tmp(b,&tmp,h)?;
            names(&tmp,&[SESSION])?;
            let (session,session_pin)=check_child(b,h,&tmp,SESSION,BASE,false)?;
            names(&session,&["qa-app.ron","cloud"])?;
            let (cloud,cloud_pin)=check_child(b,h,&session,"cloud",CLOUD,false)?;
            names(&cloud,&[])?;
            let (seed_path,seed_pin)=check_child(b,h,&session,"qa-app.ron",SEED,true)?;
            // Reopen the pinned regular inode, never create/truncate a file.
            let seed=OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC)
                .open(fd_path(&seed_path)).map_err(|_|"seed_open")?;
            seed_bytes(b,h,&seed,seed_pin)?;
            Ok(Self{tmp,tmp_pin,session,session_pin,cloud,cloud_pin,seed,seed_pin})
        }
        fn recheck(&self,b:&mut Budget,h:&Hello,held:bool)->Check<Vec<Pin>> {
            let fresh_tmp=open_root("/tmp")?;
            require(identity(check_tmp(b,&fresh_tmp,h)?,self.tmp_pin)
                && identity(check_tmp(b,&self.tmp,h)?,self.tmp_pin),"tmp_changed")?;
            names(&self.tmp,&[SESSION])?;
            require(identity(pin(b,&self.session,BASE)?,self.session_pin)
                && identity(pin(b,&self.cloud,CLOUD)?,self.cloud_pin),"pin_changed")?;
            let s=same_child(b,h,&fresh_tmp,SESSION,BASE,self.session_pin,false)?;
            names(&s,&["qa-app.ron","cloud"])?;
            let c=same_child(b,h,&s,"cloud",CLOUD,self.cloud_pin,false)?;
            let _seed_path=same_child(b,h,&s,"qa-app.ron",SEED,self.seed_pin,true)?;
            seed_bytes(b,h,&self.seed,self.seed_pin)?;
            lock(&s,held)?;
            lock(&c,held)?;
            let mut children=Vec::new();
            if held {
                names(&c,&["play-1"])?;
                let path=format!("{CLOUD}/play-1");
                let (play,p)=check_child(b,h,&c,"play-1",&path,false)?;
                children.push(p);
                names(&play,&CHILDREN)?;
                for name in CHILDREN {
                    let (dir,p)=check_child(b,h,&play,name,&format!("{path}/{name}"),false)?;
                    names(&dir,&[])?;
                    children.push(p);
                }
            } else {
                names(&c,&[])?;
            }
            Ok(children)
        }
    }
    fn run(b:&mut Budget)->Check<()> {
        let args:Vec<_>=std::env::args_os().skip(1).collect();
        require(args.len()==1 && args[0]==OsStr::new("--w121-rust-scope-only"),"args")?;
        // No /tmp access until all service/pid/environment/protocol evidence
        // and the read-only root and namespace topology have been checked.
        let h=hello(&b.line(false)?)?;
        identities(b,&h)?;
        let pipes=pipe_binding(b,&h)?;
        root_ro()?;
        let mount=b.fixed("/proc/self/mountinfo",4<<20)?;
        verify_mounts(&mount,&h)?;
        let tree=Tree::open(b,&h)?;
        tree.recheck(b,&h,false)?;
        require(mount==b.fixed("/proc/self/mountinfo",4<<20)?,"mount_changed")?;
        identities(b,&h)?;
        b.quiet_input()?;
        require(!client::store::qa_transfers_active(),"scope_preexisting")?;
        b.check()?;
        // The *only* operation able to write: the production API creates the
        // fixed synthetic play-1 subtree, and retains its actual directory locks.
        client::store::begin_qa_transfers(Some(&tree.seed),None,Some(OsStr::new(CLOUD)),Some(OsStr::new("1")))
            .map_err(|_|"scope_refused")?;
        require(client::store::qa_transfers_active(),"scope_inactive")?;
        let created=tree.recheck(b,&h,true)?;
        require(mount==b.fixed("/proc/self/mountinfo",4<<20)?,"mount_changed")?;
        b.quiet_input()?;
        b.emit(1,&format!("HELD1 {} {} {} {} {} {} 12\n",h.nonce,std::process::id(),h.mount,
            tree.session_pin.ino,tree.cloud_pin.ino,tree.seed_pin.ino))?;
        ack(&b.line(true)?,&h)?;
        identities(b,&h)?;
        // At this point product + witness pins are intentionally open. The
        // original inheritance gate ran before those opens. Rebind the pipe
        // pair and exact peer without reclassifying our own new pins as inherited.
        parent_pairs(b,&h,pipes,true)?;
        root_ro()?;
        require(mount==b.fixed("/proc/self/mountinfo",4<<20)?,"mount_changed")?;
        let again=tree.recheck(b,&h,true)?;
        require(created.len()==13 && again.len()==13 && created.into_iter().zip(again).all(|(p,q)|identity(p,q)),
            "play_changed")?;
        require(client::store::qa_transfers_active() && mount==b.fixed("/proc/self/mountinfo",4<<20)?,"scope_changed")?;
        b.emit(1,&format!("DONE1 {}\n",h.nonce))
    }
    pub fn main()->std::process::ExitCode {
        let mut b=Budget::new();
        match run(&mut b) {
            Ok(())=>std::process::ExitCode::SUCCESS,
            Err(stage)=> {
                // Never expose a raw I/O error, argv, path or environment.
                let _=b.emit(2,&format!("HOLD {stage}\n"));
                std::process::ExitCode::FAILURE
            }
        }
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64",not(test)))]
fn main()->std::process::ExitCode {live::main()}
#[cfg(not(all(target_os="linux",target_arch="aarch64",not(test))))]
fn main()->std::process::ExitCode {std::process::ExitCode::FAILURE}

#[cfg(test)]
mod tests {
    use super::*;
    const HELLO:&[u8]=b"SCOPE1 11111111111111111111111111111111 22222222222222222222222222222222 42 99 abcdef01-2345-6789-abcd-ef0123456789 10 20 30 0:49 0:73 60\n";
    fn h()->Hello {hello(HELLO).unwrap()}
    fn edited(old:&str,new:&str)->Vec<u8> {std::str::from_utf8(HELLO).unwrap().replace(old,new).into_bytes()}
    #[test]
    fn w121_rust_scope_wire_rejects_malformed_replay_extra_and_wrong_ack() {
        let h=h();
        assert!(ack(b"ACK1 11111111111111111111111111111111\n",&h).is_ok());
        for line in [edited("42 99","042 99"),edited("42 99","1 99"),edited("0:49 0:73","0:49 0:49"),
            edited("22222222222222222222222222222222","11111111111111111111111111111111"),
            edited("abcdef01","ABCDEF01"), edited("60\n","60\nACK1 trailing\n"),
            edited("60\n","60"), edited(" 42 ","  42 "), edited(" 42 ","\t42 ")] {
            assert!(hello(&line).is_err());
        }
        for line in [b"ACK1 22222222222222222222222222222222\n".as_slice(),
            b"ACK1 11111111111111111111111111111111\n\n",b"ACK1 11111111111111111111111111111111 extra\n"] {
            assert!(ack(line,&h).is_err());
        }
        assert!(fields(&vec![b'x';LIMIT+1]).is_err());
        assert!(time_left(std::time::Duration::from_millis(4999)).is_ok());
        assert!(time_left(std::time::Duration::from_secs(5)).is_err());
        assert!(time_left(std::time::Duration::from_secs(6)).is_err());
        // Linux poll can report POLLIN|POLLHUP or HUP alone after the final
        // writer closes. Neither is proof of EOF until read returns zero.
        for requested in [false,true] {
            assert!(poll_result(true,requested,true,false,true).is_ok());
            assert!(poll_result(true,requested,true,false,false).is_err());
            assert!(poll_result(true,requested,true,true,true).is_err());
        }
        for eof_ok in [false,true] {
            assert!(poll_result(false,true,false,false,eof_ok).is_err());
            assert!(poll_result(true,false,false,false,eof_ok).is_err());
            assert!(poll_result(true,true,false,false,eof_ok).is_ok());
        }
        let valid=b"ACK1 11111111111111111111111111111111\n";
        // Every byte is a separate successful read. The trailing read is the
        // real EOF event, not inferred from poll. Errors retain their stage.
        let read=|input:&[u8],tail:Check<Option<u8>>| {
            let mut bytes=input.iter().copied();
            wire_line(true,||bytes.next().map_or_else(||tail,|b|Ok(Some(b))))
        };
        assert_eq!(read(valid,Ok(None)).unwrap(),valid);
        assert!(read(&valid[..valid.len()-1],Ok(None)).is_err());
        assert!(read(b"",Ok(None)).is_err());
        assert_eq!(read(valid,Ok(Some(b'X'))),Err("ack_eof"));
        assert_eq!(read(valid,Err("timeout")),Err("timeout"));
        assert_eq!(read(&valid[..8],Err("timeout")),Err("timeout"));
        assert!(read(&vec![b'X';LIMIT],Ok(None)).is_err());
        let mut bytes=HELLO.iter().copied();
        assert_eq!(wire_line(false,||bytes.next().map_or(Err("unexpected EOF read"),|b|Ok(Some(b)))).unwrap(),HELLO);
    }
    #[test]
    fn w121_rust_scope_process_policy_rejects_wrong_parent_caps_and_network() {
        let raw="PPid:\t42\nUid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nNoNewPrivs:\t1\nUmask:\t0077\nCapInh:\t0000\nCapPrm:\t0000\nCapEff:\t0000\nCapBnd:\t0000\nCapAmb:\t0000\n";
        assert!(status(raw,42).is_ok());
        assert!(status(raw,1).is_err());
        for (a,b) in [("1000 1000","0 1000"),("CapBnd:\t0000","CapBnd:\t0001"),
            ("CapInh:\t0000","CapInh:\t0001"),("NoNewPrivs:\t1","NoNewPrivs:\t0"),("Umask:\t0077","Umask:\t0022")] {
            assert!(status(&raw.replace(a,b),42).is_err());
        }
        let n=Ns{user:10,mnt:25,net:35};
        assert!(bound_ns(&h(),n,n).is_ok());
        for bad in [Ns{mnt:20,..n},Ns{net:30,..n},Ns{user:11,..n}] {
            assert!(bound_ns(&h(),bad,bad).is_err());
            assert!(bound_ns(&h(),n,bad).is_err());
        }
        assert!(python_exe("/usr/bin/python3.13"));
        assert!(!python_exe("/usr/bin/python3.13 (deleted)"));
        assert!(unit_name("0::/system.slice/agy-qa-play-scope-1234567890abcdef.service\n"));
        assert!(!unit_name("0::/system.slice/agy-qa-play-scope-1234567890abcdef.service\nextra\n"));
        assert!(complete_map("0 0 4294967295\n"));
        assert!(!complete_map("1000 1000 1\n"));
        assert!(lo_only("h1\nh2\n lo: 0\n"));
        assert!(!lo_only("h1\nh2\n lo: 0\n eth0: 0\n"));
        assert!(check_pipe_pair((1,5),(1,5),true).is_ok());
        assert!(check_pipe_pair((1,5),(1,6),true).is_err());
        assert!(check_pipe_pair((1,5),(1,5),false).is_err());
        use PipeMode::{Read,Write,Other};
        let mk=|id,mode|PipeEnd{id,mode,anonymous:true};
        let ids=[(1,5),(1,6),(1,7)];
        let child=[mk(ids[0],Read),mk(ids[1],Write),mk(ids[2],Write)];
        assert_eq!(child_pipes(child).unwrap(),ids);
        assert!(child_pipes([child[0],child[1],child[1]]).is_err());
        assert!(child_pipes([child[0],child[1],mk(ids[2],Read)]).is_err());
        let parent=[mk(ids[0],Write),mk(ids[1],Read),mk(ids[2],Read)];
        assert!(parent_triplet(ids,&parent,false).is_ok());
        assert!(parent_triplet(ids,&parent[1..],true).is_ok());
        assert!(parent_triplet(ids,&[parent[2],parent[0],parent[1],mk((1,8),Other)],false).is_ok());
        for i in 0..3 {
            let mut missing=parent.to_vec(); missing.remove(i);
            assert!(parent_triplet(ids,&missing,false).is_err());
            let mut duplicate=parent.to_vec(); duplicate.push(parent[i]);
            assert!(parent_triplet(ids,&duplicate,false).is_err());
            let mut wrong=parent; wrong[i].mode=child[i].mode;
            assert!(parent_triplet(ids,&wrong,false).is_err());
            let mut extra_wrong=parent.to_vec(); extra_wrong.push(wrong[i]);
            assert!(parent_triplet(ids,&extra_wrong,false).is_err());
            let mut nonanonymous=parent; nonanonymous[i].anonymous=false;
            assert!(parent_triplet(ids,&nonanonymous,false).is_err());
            let mut other=parent; other[i].mode=Other;
            assert!(parent_triplet(ids,&other,false).is_err());
            let mut wrong_dev=parent; wrong_dev[i].id.0=2;
            assert!(parent_triplet(ids,&wrong_dev,false).is_err());
        }
        for mode in [Read,Write,Other] {
            assert!(parent_triplet(ids,&[parent[1],parent[2],mk(ids[0],mode)],true).is_err());
        }
        for i in 1..3 {
            assert!(parent_triplet(ids,&[parent[i]],true).is_err());
            assert!(parent_triplet(ids,&[parent[1],parent[2],parent[i]],true).is_err());
            assert!(parent_triplet(ids,&[parent[1],parent[2],child[i]],true).is_err());
        }
    }
    const MOUNTS:&str="1 2 0:1 / / ro - ext4 none rw\n\
7 1 0:9 / /var/home ro - btrfs none rw\n\
8 7 0:9 /armada /var/home/armada ro - btrfs none rw\n\
9 1 179:1 / /run/media/armada/EG8Y7 ro - ext4 none rw\n\
59 1 0:49 / /tmp ro - tmpfs tmpfs rw\n\
60 59 0:73 / /tmp rw,nosuid,nodev,noexec - tmpfs tmpfs rw,size=8192k,nr_inodes=64\n";
    #[test]
    fn w121_rust_scope_mounts_reject_host_alias_shared_nested_and_missing_policy() {
        assert!(verify_mounts(MOUNTS,&h()).is_ok());
        for (a,b) in [("60 59","59 59"),("0:73","0:49"),("0:73 / /tmp","0:74 / /tmp"),
            ("noexec -","noexec shared:3 -"),("noexec -","noexec,ro -"),
            ("nr_inodes=64","nr_inodes=65"),("/var/home/armada ro","/var/home/armada rw")] {
            assert!(verify_mounts(&MOUNTS.replace(a,b),&h()).is_err(),"{a}");
        }
        for extra in ["61 60 0:75 / /tmp/extra ro - tmpfs none rw\n",
            "61 1 0:73 / /alias ro - tmpfs none rw\n"] {
            assert!(verify_mounts(&format!("{MOUNTS}{extra}"),&h()).is_err());
        }
    }
    #[test]
    fn w121_rust_scope_seed_tree_and_lock_policy_rejects_non_fixture() {
        let h=h();
        let seed=Pin{dev:h.tmp,ino:5,mount:h.mount,uid:1000,gid:1000,mode:0o600,nlink:1,size:3,kind:REGULAR};
        assert!(check_pin(seed,&h,true).is_ok());
        assert!(marker_bytes(b"{}\n").is_ok());
        assert!(marker_bytes(b"[]\n").is_err());
        assert!(marker_bytes(b"{}\nX").is_err());
        for bad in [Pin{mode:0o644,..seed},Pin{mount:61,..seed},Pin{dev:h.host_tmp,..seed},
            Pin{kind:0o120000,..seed},Pin{nlink:2,..seed},Pin{size:4,..seed},Pin{uid:0,..seed}] {
            assert!(check_pin(bad,&h,true).is_err());
        }
        let dir=Pin{kind:DIRECTORY,mode:0o700,nlink:2,size:40,..seed};
        assert!(check_pin(dir,&h,false).is_ok());
        assert!(exact_names(vec!["cloud".into(),"qa-app.ron".into()],&["qa-app.ron","cloud"]).is_ok());
        assert!(exact_names(vec!["play-1".into()],&[]).is_err());
        assert!(exact_names(vec!["unknown".into()],&["play-1"]).is_err());
        assert!(lock_result(false,true,false).is_ok());
        assert!(lock_result(true,false,true).is_ok());
        for (held,a,w) in [(true,true,false),(true,false,false),(false,false,true),(false,false,false)] {
            assert!(lock_result(held,a,w).is_err());
        }
    }
}
