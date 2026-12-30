//! Demand-gated, bounded latest sample. SDK calls use only try_lock; they never wait on a socket.
use super::wire::Axes;
use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};
#[derive(Default)]
struct State {
    stopped: bool,
    interest: Option<Instant>,
    expires: Option<Instant>,
    next: Option<Axes>,
}
#[derive(Default)]
pub(super) struct Feed {
    state: Mutex<State>,
    wake: Condvar,
}
impl Feed {
    /// The sole worker owns the bounded-I/O stream. No state lock spans a read.
    pub(super) fn drive<S: std::io::Read + std::io::Write>(&self, stream: &mut S, id: (u64, u32)) {
        const RATE: Duration = Duration::from_millis(4);
        while self.wait_for_interest() {
            let Ok((started, axes)) = super::wire::read_one(stream, id) else {
                break;
            };
            // Consume late frames but never publish them; a missed sample does not reconnect.
            self.publish(started, axes);
            std::thread::sleep(RATE.saturating_sub(started.elapsed()));
        }
        self.stop();
    }
    pub(super) fn closed(&self) -> bool {
        self.state.lock().map_or(true, |s| s.stopped)
    }
    pub(super) fn stop(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.stopped = true;
            s.next = None;
            s.expires = None;
        }
        self.wake.notify_all();
    }
    pub(super) fn wait_for_interest(&self) -> bool {
        let Ok(s) = self.state.lock() else {
            return false;
        };
        self.wake
            .wait_timeout_while(s, Duration::from_secs(1), |s| {
                !s.stopped && s.interest.is_none_or(|t| Instant::now() >= t)
            })
            .is_ok_and(|(s, _)| {
                !s.stopped && s.interest.is_some_and(|until| Instant::now() < until)
            })
    }
    pub(super) fn publish(&self, sent: Instant, value: Axes) {
        if let Ok(mut s) = self.state.lock() {
            if s.stopped {
                return;
            }
            let now = Instant::now();
            let expiry = sent + Duration::from_micros(value.us.into());
            if now >= expiry || s.interest.is_none_or(|until| now >= until) {
                s.next = None;
                s.expires = None;
            } else {
                s.next = Some(value);
                s.expires = Some(expiry);
            }
        }
    }
    fn inspect<T>(&self, consume: impl FnOnce(&mut State) -> T) -> Option<T> {
        let mut s = self.state.try_lock().ok()?;
        if s.stopped {
            return None;
        }
        let now = Instant::now();
        let wake = s.interest.is_none_or(|t| now >= t);
        s.interest = Some(now + Duration::from_millis(64));
        if wake {
            self.wake.notify_one();
        }
        if s.expires.is_none_or(|e| now >= e) {
            s.next = None;
            return None;
        }
        Some(consume(&mut s))
    }
    pub(super) fn seat(&self) -> bool {
        self.inspect(|_| ()).is_some()
    }
    pub(super) fn take(&self) -> Option<Axes> {
        self.inspect(|s| s.next.take()).flatten()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    static SAMPLE: Axes = Axes {
        epoch: 3,
        device: 9,
        manual: [0, 0],
        output: [10, -2],
        us: 20_000,
    };
    #[test]
    fn latest_once_no_replay_or_post_stop() {
        let f = Feed::default();
        assert!(!f.seat());
        f.publish(Instant::now(), SAMPLE);
        assert!(f.seat());
        assert_eq!(f.take(), Some(SAMPLE));
        assert_eq!(f.take(), None);
        f.stop();
        f.publish(Instant::now(), SAMPLE);
        assert!(!f.seat());
        assert_eq!(f.take(), None);
    }
    #[test]
    fn delayed_reply_cannot_revive_seat() {
        let f = Feed::default();
        f.seat();
        f.publish(Instant::now(), SAMPLE);
        f.publish(Instant::now() - Duration::from_millis(20), SAMPLE);
        assert!(!f.seat());
        assert_eq!(f.take(), None);
    }
    #[test]
    fn sdk_does_not_wait_for_worker_io_and_eof_retires_sample() {
        use std::{
            io,
            sync::{Arc, mpsc},
            thread,
        };
        struct Io {
            ask: mpsc::Sender<()>,
            frames: mpsc::Receiver<[u8; super::super::wire::FRAME]>,
        }
        impl io::Write for Io {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                assert_eq!(buf, &[super::super::wire::READ]);
                self.ask.send(()).unwrap();
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl io::Read for Io {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.frames.recv_timeout(Duration::from_secs(2)) {
                    Ok(frame) => {
                        assert_eq!(frame.len(), buf.len());
                        buf.copy_from_slice(&frame);
                        Ok(frame.len())
                    }
                    Err(_) => Ok(0),
                }
            }
        }
        let feed = Arc::new(Feed::default());
        let run = feed.clone();
        let (ask, requests) = mpsc::channel();
        let (tx, frames) = mpsc::channel();
        let worker = thread::spawn(move || {
            run.drive(&mut Io { ask, frames }, (SAMPLE.epoch, SAMPLE.device))
        });
        assert!(!feed.seat());
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        // Worker is blocked waiting for this test to supply data. The SDK thread still returns.
        assert!(feed.take().is_none());
        tx.send(SAMPLE.encode()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(v) = feed.take() {
                assert_eq!(v, SAMPLE);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(feed.take(), None);
        drop(tx);
        worker.join().unwrap();
        assert!(feed.closed());
        assert!(!feed.seat());
        assert_eq!(feed.take(), None);
    }
}
