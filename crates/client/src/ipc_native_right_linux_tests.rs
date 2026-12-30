//! Isolated Linux socket integration. No login, game, production bootstrap, physical
//! input or device: the kernel authenticates a child of this test binary; the
//! authorized source supplies only these in-memory axis values.
use super::{fixture_mailbox::Feed, right_wire as wire, serve};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

const KEY: &str = "00000000000000000000000000000000"; // fixture only
const ID: (u64, u32) = (19, 3);
const SYNC: &str = "M23_FIXTURE_READY";

fn change_barrier() {
    println!("\n{SYNC}");
    std::io::stdout().flush().unwrap();
    let mut go = [0u8; 1];
    std::io::stdin().read_exact(&mut go).unwrap();
    assert_eq!(go, [1]);
}

#[test]
fn linux_native_right_isolated_guest() {
    let Ok(mode) = std::env::var("AURORA_M23_FIXTURE_CASE") else {
        return;
    };
    assert!(matches!(
        mode.as_str(),
        "samples" | "layout" | "revoke" | "worker"
    ));
    // Never take a network address from the caller. Only our test parent's reserved
    // abstract namespace is usable. There is no discovery or production bootstrap.
    let parent = unsafe { libc::getppid() } as u32;
    let name = format!("m23-isolated-right-{parent}-{mode}");
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    let mut stream = UnixStream::connect_addr(&addr).unwrap();
    let deadline = Some(Duration::from_millis(1250));
    stream.set_read_timeout(deadline).unwrap();
    stream.set_write_timeout(deadline).unwrap();
    assert!(wire::peer_is_host(&stream, parent));
    stream.write_all(KEY.as_bytes()).unwrap();
    if mode == "worker" {
        // Drive the same dedicated worker as the real SDK and let it observe the
        // server shutdown itself; never manually clear the test mailbox.
        let feed = Arc::new(Feed::default());
        let reader = feed.clone();
        let thread = std::thread::spawn(move || reader.drive(&mut stream, ID));
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(v) = feed.take() {
                assert_eq!(v.output, [80, -41]);
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::yield_now();
        }
        change_barrier();
        let until = std::time::Instant::now() + Duration::from_millis(900);
        while !feed.closed() {
            let _ = feed.seat();
            assert!(std::time::Instant::now() < until);
            std::thread::yield_now();
        }
        thread.join().unwrap();
        assert!(!feed.seat());
        assert!(feed.take().is_none());
        return;
    }
    let feed = Feed::default();
    assert!(!feed.seat());
    let mut read = |delay: bool| {
        let (sent, axes) = wire::read_one(&mut stream, ID).unwrap();
        if delay {
            std::thread::sleep(Duration::from_millis(4));
        }
        feed.publish(sent, axes);
        wire::selected([("right_joystick", "joystick_move", 1)].into_iter(), || {
            feed.take().map(|v| v.output)
        })
    };
    assert_eq!(read(false), Some([80, -41]));
    assert_eq!(feed.take(), None);
    if mode == "samples" {
        assert_eq!(read(false), Some([-11, 7]));
        assert_eq!(read(true), None);
        assert!(!feed.seat());
    } else {
        // Synchronization is outside the protocol: the parent changes the layout or
        // drops the exact launch lease *before* allowing this process to continue.
        change_barrier();
        if mode == "layout" {
            stream.write_all(&[wire::READ]).unwrap();
        }
        // On revoke there is no READ to wake the server. EOF must precede its 2 s idle timeout.
        let mut next = [0u8; wire::FRAME];
        assert_eq!(stream.read(&mut next).unwrap(), 0);
        feed.stop();
        assert!(feed.take().is_none());
        assert!(!feed.seat());
    }
}

async fn scenario(mode: &'static str) {
    let name = format!("m23-isolated-right-{}-{mode}", std::process::id());
    let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    let listener = UnixListener::bind_addr(&address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
    let test = format!(
        "{}::linux_native_right_isolated_guest",
        module_path!().split_once("::").unwrap().1
    );
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture", "--test-threads=1"])
        .env("AURORA_M23_FIXTURE_CASE", mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert_ne!(pid, std::process::id());
    let (tx, rx) = tokio::sync::watch::channel(());
    let current = Arc::new(AtomicBool::new(true));
    let scope = current.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let reads = count.clone();
    let server = tokio::spawn(serve(
        listener,
        pid,
        KEY.into(),
        ID,
        rx,
        move || scope.load(Ordering::Acquire),
        move || {
            let n = reads.fetch_add(1, Ordering::AcqRel);
            Some(match if mode == "worker" { 0 } else { n } {
                0 => (ID.0, ID.1, [80, -41], [30, 30], 20_000),
                1 => (ID.0, ID.1, [0, 0], [-11, 7], 20_000),
                _ => (ID.0, ID.1, [0, 0], [3, 4], 1),
            })
        },
    ));
    let finished = tokio::task::spawn_blocking(move || {
        let stdout = child.stdout.take().unwrap();
        let mut saw_change = false;
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if line.trim() == SYNC {
                assert!(!saw_change);
                saw_change = true;
                match mode {
                    "layout" => current.store(false, Ordering::Release),
                    "revoke" | "worker" => {
                        let _ = tx.send(());
                    }
                    _ => panic!("unexpected transition"),
                }
                child.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
            }
        }
        let status = child.wait().unwrap();
        assert!(status.success(), "fixture exited {status}");
        assert_eq!(saw_change, mode != "samples");
    });
    tokio::time::timeout(Duration::from_secs(8), finished)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
    let n = count.load(Ordering::Acquire);
    if mode == "worker" {
        assert!(n >= 1);
    } else {
        assert_eq!(n, if mode == "samples" { 3 } else { 1 });
    }
}

#[tokio::test]
async fn linux_native_right_unix_current_process_samples_and_timeout() {
    scenario("samples").await;
}
#[tokio::test]
async fn linux_native_right_unix_layout_change_retires_reader() {
    scenario("layout").await;
}
#[tokio::test]
async fn linux_native_right_unix_revoke_wakes_idle_reader() {
    scenario("revoke").await;
}

#[tokio::test]
async fn linux_native_right_unix_sdk_worker_retires_after_revoke() {
    scenario("worker").await;
}
