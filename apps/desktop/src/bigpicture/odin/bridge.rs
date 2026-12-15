//! Full-duplex socket inherited as the guard's stdin. No listener in the
//! user runtime directory. Closing the last client endpoint initiates
//! rollback even when the GUI panics or is terminated.
use super::{
    gate::Key,
    plumber::{self, Lease, Result},
};
use crate::{
    bigpicture::{Dir, Press},
    odin_layer::Wake,
};
use std::{
    env,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::parent_id},
    },
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::timeout,
};

pub(super) enum Event {
    Press(Press),
    Ended,
}

pub(super) struct Bridge {
    pub events: mpsc::Receiver<Event>,
    socket: UnixStream,
}

pub(super) fn enabled() -> bool {
    env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && env::var("AURORA_MENU_CONTROLLER").as_deref() == Ok("1")
        && env::var_os("AURORA_WAYLAND_PROBE").is_none()
        && env::var_os("AURORA_ISOLATED_PROBE").is_none()
        && env::var_os("WAYLAND_DISPLAY").is_some()
        && !env::args_os().any(|arg| arg == "--demo")
}

pub(crate) fn guard() -> Result<()> {
    if !enabled() {
        return Err("dedicated session required".into());
    }
    let parent = parent_id();
    if parent <= 1 || !crate::odin_controller::same_parent(parent, &Path::new("/proc").join(parent.to_string()))? {
        return Err("missing Aurora parent".into());
    }
    let channel = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    channel.set_nonblocking(true)?;
    let mut bytes = [0; 12];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let tag = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut channel = tokio::net::UnixStream::from_std(channel)?;
            if channel.peer_cred()?.pid() != Some(parent as i32) {
                return Err("unverified control socket".into());
            }
            let mut term = signal(SignalKind::terminate())?;
            let mut intr = signal(SignalKind::interrupt())?;
            let mut hangup = signal(SignalKind::hangup())?;
            // Handlers stay installed until the rollback is complete.
            let mut lease = timeout(Duration::from_secs(4), async {
                Lease::new(zbus::Connection::system().await?, &tag).await
            })
            .await??;
            timeout(Duration::from_secs(3), lease.handshake(&mut channel, &tag)).await??;
            let result = tokio::select! {
                result=lease.run(channel)=>result,
                _=term.recv()=>Ok(()),
                _=intr.recv()=>Ok(()),
                _=hangup.recv()=>Ok(()),
            };
            timeout(Duration::from_secs(4), lease.restore()).await??;
            result
        })
}

impl Bridge {
    pub fn start(ctx: &egui::Context) -> Result<Self> {
        if !enabled() {
            return Err("menu control is not enabled".into());
        }
        let (socket, child) = UnixStream::pair()?;
        socket.set_write_timeout(Some(Duration::from_millis(8)))?;
        let mut receiver = socket.try_clone()?;
        let (tx, events) = mpsc::sync_channel(64);
        let wake = Wake::new(ctx);
        let mut cmd = Command::new(env::current_exe()?);
        cmd.arg("--odin-menu-guard")
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null());
        std::thread::Builder::new().name("odin-menu-input".into()).spawn(move || {
            match cmd.spawn() {
                Ok(mut process) => {
                    drop(cmd);
                    let mut receipt = match plumber::Receipt::accept(&mut receiver) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            eprintln!("aurora-menu-input: {e}");
                            let _ = receiver.shutdown(std::net::Shutdown::Write);
                            None
                        }
                    };
                    let mut buf = [0];
                    let mut sending = true;
                    while receiver.read_exact(&mut buf).is_ok() {
                        if receipt.as_mut().is_some_and(|r| r.update(buf[0])) || !sending {
                            continue;
                        }
                        let Some(key) = decode(buf[0]) else {
                            continue;
                        };
                        if tx.try_send(Event::Press(key)).is_err() {
                            // Keep draining ownership notifications, even if
                            // the UI has gone away during an in-flight write.
                            sending = false;
                            let _ = receiver.shutdown(std::net::Shutdown::Write);
                            continue;
                        }
                        wake.request();
                    }
                    if process.wait().is_ok_and(|status| !status.success())
                        && let Some(receipt) = receipt
                    {
                        if let Err(e) = receipt.rescue() {
                            eprintln!("aurora-menu-input: emergency restore: {e}");
                        }
                    }
                }
                Err(e) => eprintln!("aurora-menu-input: {e}"),
            }
            if tx.try_send(Event::Ended).is_ok() {
                wake.request();
            }
        })?;
        Ok(Self { events, socket })
    }

    pub fn notify(&mut self, command: u8) {
        debug_assert!(matches!(command, plumber::MAPPED | plumber::ACK | plumber::CLOSED));
        if self.socket.write_all(&[command]).is_err() {
            let _ = self.socket.shutdown(std::net::Shutdown::Write);
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Write);
    }
}

fn decode(code: u8) -> Option<Press> {
    let button = match code {
        k if k == Key::Guide as u8 => Press::Guide,
        k if k == Key::Quick as u8 => Press::QuickAccess,
        k if k == Key::South as u8 => Press::A,
        k if k == Key::East as u8 => Press::B,
        k if k == Key::North as u8 => Press::Y,
        k if k == Key::West as u8 => Press::X,
        k if k == Key::Up as u8 => Press::Move(Dir::Up),
        k if k == Key::Down as u8 => Press::Move(Dir::Down),
        k if k == Key::Left as u8 => Press::Move(Dir::Left),
        k if k == Key::Right as u8 => Press::Move(Dir::Right),
        k if k == Key::L1 as u8 => Press::Lb,
        k if k == Key::R1 as u8 => Press::Rb,
        k if k == Key::L2 as u8 => Press::Lt,
        k if k == Key::R2 as u8 => Press::Rt,
        k if k == Key::L3 as u8 => Press::L3,
        k if k == Key::R3 as u8 => Press::R3,
        k if k == Key::Start as u8 => Press::Start,
        k if k == Key::Select as u8 => Press::B,
        k if k == Key::Keyboard as u8 => Press::ToggleOsk,
        _ => return None,
    };
    Some(button)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_distinguishes_controls_from_input() {
        assert_eq!(decode(Key::Guide as u8), Some(Press::Guide));
        assert_eq!(decode(Key::Quick as u8), Some(Press::QuickAccess));
        assert_eq!(decode(Key::R1 as u8), Some(Press::Rb));
        assert_eq!(decode(Key::Keyboard as u8), Some(Press::ToggleOsk));
        assert_eq!(decode(plumber::CLOSED), None);
        assert_eq!(decode(u8::MAX), None);
    }
}
