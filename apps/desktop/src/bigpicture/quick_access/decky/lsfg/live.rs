//! A read-only, event-driven subscription for the visible game's frame cards.
//! Watch directories because the layer can atomically replace its JSON file.
//! Never wake the UI on unrelated writes or reload a profile being edited.
use super::model::{self, Sample};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

const LIMIT: Duration = Duration::from_millis(500);

pub(super) struct Feed {
    rx: watch::Receiver<Option<Sample>>,
    task: JoinHandle<()>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Feed {
    pub fn start(rt: &tokio::runtime::Handle, id: u32, ctx: egui::Context) -> Self {
        let (tx, rx) = watch::channel(None);
        let task = rt.spawn(async move {
            // If inotify is unavailable the manual snapshot and its expiry
            // remain usable. No timer retries a failed watch or reads files.
            let _ = follow(id, tx, ctx).await;
        });
        Self { rx, task }
    }
    pub fn collect(&mut self, sample: &mut Option<Sample>) {
        if self.rx.has_changed().unwrap_or(false) {
            let next = self.rx.borrow_and_update().clone();
            if next.is_none()
                && let Some(old) = sample
            {
                // Keep only the "expired" state for the visible page. Never
                // give removed or invalid samples another freshness window.
                old.expires = std::time::Instant::now();
            } else {
                *sample = next;
            }
        }
    }
}

struct Changes {
    file: AsyncFd<File>,
    filename: Vec<u8>,
}

impl Changes {
    fn new(dirs: impl Iterator<Item = File>, id: u32) -> io::Result<Self> {
        if id == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: inotify_init1 only takes these flag bits.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: inotify_init1 returned a fresh descriptor owned by us.
        let file = unsafe { File::from_raw_fd(fd) };
        let mut watching = false;
        for dir in dirs {
            // Point to an already-opened, verified directory, not a path
            // that could be replaced between validation and subscription.
            let via = CString::new(format!("/proc/self/fd/{}", dir.as_raw_fd())).unwrap();
            let mask = libc::IN_ONLYDIR | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE;
            // SAFETY: file, dir and the NUL-terminated path outlive this call.
            watching |= unsafe { libc::inotify_add_watch(file.as_raw_fd(), via.as_ptr(), mask) } >= 0;
        }
        if !watching {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Self {
            // SAFETY: this File owns the inotify descriptor exclusively and
            // is never replaced, exposed or closed until the AsyncFd drops.
            file: unsafe { AsyncFd::register_with_interest(file, tokio::io::Interest::READABLE) }?,
            filename: format!("status-{id}.json").into_bytes(),
        })
    }

    async fn next(&self) -> io::Result<()> {
        let mut buf = [0u8; 8192];
        loop {
            let mut ready = self.file.readable().await?;
            let n = match ready.try_io(|f| f.get_ref().read(&mut buf)) {
                Err(_) => continue,
                Ok(r) => r?,
            };
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if relevant(&buf[..n], &self.filename)? {
                return Ok(());
            }
        }
    }
}

fn relevant(mut bytes: &[u8], filename: &[u8]) -> io::Result<bool> {
    let head = size_of::<libc::inotify_event>();
    while !bytes.is_empty() {
        if bytes.len() < head {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: the entire fixed-size integer header is present. read_unaligned
        // accepts byte buffers, and we check the variable tail before slicing.
        let item = unsafe { bytes.as_ptr().cast::<libc::inotify_event>().read_unaligned() };
        let len = item.len as usize;
        bytes = &bytes[head..];
        if len > bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if item.mask & libc::IN_Q_OVERFLOW != 0
            || (item.mask & libc::IN_ISDIR == 0 && bytes[..len].split(|b| *b == 0).next() == Some(filename))
        {
            return Ok(true);
        }
        bytes = &bytes[len..];
    }
    Ok(false)
}

async fn follow(id: u32, tx: watch::Sender<Option<Sample>>, ctx: egui::Context) -> io::Result<()> {
    let dirs = directories::BaseDirs::new().ok_or(io::ErrorKind::NotFound)?;
    let changes = Changes::new(model::report_dirs(dirs.home_dir(), dirs.runtime_dir()), id)?;
    // An immediate read closes the race between the initial snapshot and
    // subscribing. At rest the only wait is the kernel readiness event.
    let mut earliest = Instant::now();
    loop {
        if earliest > Instant::now() {
            sleep_until(earliest).await
        }
        let sample = tokio::task::spawn_blocking(move || {
            let d = directories::BaseDirs::new()?;
            model::telemetry(d.home_dir(), d.runtime_dir(), id)
        })
        .await
        .map_err(io::Error::other)?;
        if tx.send(sample).is_err() {
            break;
        }
        ctx.request_repaint();
        earliest = Instant::now() + LIMIT;
        changes.next().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::time::timeout;

    #[test]
    fn malformed_event_is_rejected_without_scanning_past_the_buffer() {
        assert_eq!(
            relevant(&[0; 3], b"status-7.json").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut broken = [0u8; size_of::<libc::inotify_event>()];
        let offset = std::mem::offset_of!(libc::inotify_event, len);
        broken[offset..offset + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(relevant(&broken, b"status-7.json").is_err());
    }

    #[tokio::test]
    async fn directory_watch_filters_other_titles_and_survives_replacement() {
        let dir = std::env::temp_dir().join(format!(
            "aurora-report-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        let live = dir.join(".cache/lsfg-vk-sgsr/live");
        fs::create_dir_all(&live).unwrap();
        let events = Changes::new(model::report_dirs(&dir, None).take(1), 7).unwrap();
        let status = live.join("status-7.json");
        let scratch = live.join("temporary");
        for other in [
            "status-77.json",
            "status-active.json",
            "7.json",
            "status-7.json.extra",
            "temporary",
        ] {
            fs::write(live.join(other), b"{}").unwrap();
        }
        let quiet = Duration::from_millis(50);
        let bound = Duration::from_secs(2);
        assert!(timeout(quiet, events.next()).await.is_err());
        fs::rename(&scratch, &status).unwrap();
        timeout(bound, events.next()).await.unwrap().unwrap();
        fs::write(&scratch, b"{}").unwrap();
        fs::rename(&scratch, &status).unwrap();
        timeout(bound, events.next()).await.unwrap().unwrap();
        fs::write(&status, b"{}").unwrap();
        timeout(bound, events.next()).await.unwrap().unwrap();
        assert!(timeout(quiet, events.next()).await.is_err());
        fs::remove_file(status).unwrap();
        timeout(bound, events.next()).await.unwrap().unwrap();
        drop(events);
        fs::remove_dir_all(&dir).unwrap();
    }
}
