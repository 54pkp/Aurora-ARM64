//! Shared accounting for unread networking messages across all transports.
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

const PEER_LIMIT: usize = 8 << 20;
const PROCESS_LIMIT: usize = 64 << 20;
pub const CHANNEL_LIMIT: usize = 64;
static USAGE: LazyLock<Mutex<Usage>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Usage {
    total: usize,
    peers: HashMap<u64, usize>,
}

impl Usage {
    fn reserve(&mut self, peer: u64, bytes: usize) -> bool {
        if bytes > PROCESS_LIMIT - self.total || bytes > PEER_LIMIT - self.peers.get(&peer).copied().unwrap_or(0) {
            return false;
        }
        self.total += bytes;
        *self.peers.entry(peer).or_default() += bytes;
        true
    }
}

struct Charge { peer: u64, bytes: usize }

impl Drop for Charge {
    fn drop(&mut self) {
        let mut usage = USAGE.lock().unwrap();
        usage.total -= self.bytes;
        let bytes = usage.peers.get_mut(&self.peer).unwrap();
        *bytes -= self.bytes;
        if *bytes == 0 { usage.peers.remove(&self.peer); }
    }
}

pub struct Queue<T>(VecDeque<(T, Charge)>);
impl<T> Default for Queue<T> {
    fn default() -> Self { Self(VecDeque::new()) }
}
impl<T> Queue<T> {
    pub fn push(&mut self, peer: u64, capacity: usize, value: T) -> bool {
        // Include the queue entry itself so empty datagrams are bounded too.
        let bytes = capacity.saturating_add(std::mem::size_of::<(T, Charge)>());
        if !USAGE.lock().unwrap().reserve(peer, bytes) { return false; }
        self.0.push_back((value, Charge { peer, bytes }));
        true
    }
    pub fn front(&self) -> Option<&T> { self.0.front().map(|(v, _)| v) }
    pub fn pop_front(&mut self) -> Option<T> { self.0.pop_front().map(|(v, _)| v) }
    pub fn drain<R: std::ops::RangeBounds<usize>>(&mut self, range: R) -> impl Iterator<Item=T> {
        self.0.drain(range).map(|(v, _)| v)
    }
    pub fn is_empty(&self) -> bool { self.0.is_empty() }
    pub fn len(&self) -> usize { self.0.len() }
}

#[test]
fn enforces_peer_and_process_limits_independently() {
    let mut usage = Usage::default();
    for peer in 0..PROCESS_LIMIT / PEER_LIMIT {
        assert!(usage.reserve(peer as u64, PEER_LIMIT));
        assert!(!usage.reserve(peer as u64, 1));
    }
    assert!(!usage.reserve(100, 1));
}

#[cfg(test)]
mod release_tests {
    use super::{Charge, PEER_LIMIT, Queue, USAGE};

    fn charged(peer: u64) -> Option<usize> {
        let (charge, total, peer_sum) = {
            let usage = USAGE.lock().unwrap();
            (usage.peers.get(&peer).copied(), usage.total, usage.peers.values().sum::<usize>())
        };
        assert_eq!(total, peer_sum, "process total must equal live peer charges");
        charge
    }

    #[test]
    fn partial_batch_cancellation_releases_only_the_drained_charges() {
        const PEER: u64 = u64::MAX - 42;
        const OTHER: u64 = u64::MAX - 43;
        let overhead = std::mem::size_of::<(u32, Charge)>();
        let mut inbox = Queue::default();
        let mut alternate = Queue::default();

        for value in 1_u32..=4 {
            assert!(inbox.push(PEER, 8, value));
        }
        assert!(alternate.push(OTHER, 12, 5_u32));

        let mut cancelled = inbox.drain(1..3);
        assert_eq!(cancelled.next(), Some(2));
        assert_eq!(charged(PEER), Some(3 * (8 + overhead)));
        assert_eq!(alternate.pop_front(), Some(5));
        assert_eq!(charged(OTHER), None);

        // Dropping a partially consumed cancellation returns unread drained charges too.
        drop(cancelled);
        assert_eq!(charged(PEER), Some(2 * (8 + overhead)));
        assert_eq!(inbox.drain(1..1).count(), 0);
        assert_eq!(charged(PEER), Some(2 * (8 + overhead)));
        assert_eq!(inbox.pop_front(), Some(1));
        assert_eq!(inbox.front(), Some(&4));
        drop(inbox);
        assert_eq!(charged(PEER), None);
    }

    #[test]
    fn closing_a_queue_reopens_its_peer_budget_without_releasing_other_queues() {
        const PEER: u64 = u64::MAX - 44;
        const OTHER: u64 = u64::MAX - 45;
        let overhead = std::mem::size_of::<(u32, Charge)>();
        let mut closing = Queue::default();
        let mut keep = Queue::default();
        let mut other = Queue::default();
        let keep_charge = 8 + overhead;
        let closing_charge = PEER_LIMIT - keep_charge;

        // Large capacities here are accounting values; no datagrams or large buffers exist.
        assert!(keep.push(PEER, 8, 1_u32));
        assert!(closing.push(PEER, closing_charge - overhead, 2_u32));
        assert!(other.push(OTHER, 16, 3_u32));
        assert_eq!(charged(PEER), Some(PEER_LIMIT));
        assert!(!keep.push(PEER, 0, 4));
        assert_eq!(keep.len(), 1);
        assert_eq!(charged(PEER), Some(PEER_LIMIT));

        drop(closing);
        assert_eq!(charged(PEER), Some(keep_charge));
        assert_eq!(charged(OTHER), Some(16 + overhead));

        assert!(keep.push(PEER, closing_charge - overhead, 4));
        assert_eq!(keep.pop_front(), Some(1));
        assert_eq!(charged(PEER), Some(closing_charge));
        assert_eq!(keep.drain(..).collect::<Vec<_>>(), vec![4]);
        assert_eq!(keep.drain(..).count(), 0);
        assert_eq!(charged(PEER), None);
        assert_eq!(other.pop_front(), Some(3));
        assert_eq!(charged(OTHER), None);
    }
}
