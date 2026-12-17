//! Async cover decode budgeter and viewport prefetch scheduler for Big Picture.
//!
//! Keeps 120 Hz (8.33 ms) frame cadence smooth when scrolling large libraries
//! (13,569+ titles) by prioritizing visible covers, cancelling stale off-screen
//! work on fast-scroll, capping per-frame GPU texture uploads, and bounding the
//! resident GPU texture set with an LRU eviction policy.

#![allow(dead_code)]

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Default per-frame texture upload cap tuned for 120 Hz (8.33 ms) headroom.
pub(crate) const DEFAULT_MAX_UPLOADS_PER_FRAME: usize = 4;

/// Default per-frame upload time budget in microseconds (1.8 ms out of 8.33 ms).
pub(crate) const DEFAULT_MAX_UPLOAD_BUDGET_US: u64 = 1_800;

/// Default maximum number of resident GPU cover textures kept in the LRU cache.
pub(crate) const DEFAULT_MAX_RESIDENT_TEXTURES: usize = 256;

/// Default maximum resident GPU cover texture bytes (96 MiB, aligned with `image_cache`).
pub(crate) const DEFAULT_MAX_RESIDENT_BYTES: usize = 96 * 1024 * 1024;

/// Scheduling priority for a cover texture request.
///
/// Lower discriminant values represent higher priority so standard `Ord`
/// naturally orders `Visible` (visible tiles) > `PrefetchNear` (next row) >
/// `PrefetchFar` (carousel / far prefetch) > `Idle` (idle background prefetch).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub(crate) enum CoverPriority {
    Visible = 0,
    PrefetchNear = 1,
    PrefetchFar = 2,
    Idle = 3,
}

/// A cover decode/upload request with priority and row distance from the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CoverRequest {
    pub(crate) app_id: u32,
    pub(crate) priority: CoverPriority,
    pub(crate) distance_rows: u32,
}

/// Strict per-frame GPU texture upload budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameUploadBudget {
    pub(crate) max_uploads_per_frame: usize,
    pub(crate) max_upload_budget_us: u64,
}

impl Default for FrameUploadBudget {
    fn default() -> Self {
        Self {
            max_uploads_per_frame: DEFAULT_MAX_UPLOADS_PER_FRAME,
            max_upload_budget_us: DEFAULT_MAX_UPLOAD_BUDGET_US,
        }
    }
}

/// Cumulative telemetry counters for diagnostics and verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SchedulerStats {
    pub(crate) cancelled_pending: u64,
    pub(crate) cancelled_ready_uploads: u64,
    pub(crate) stale_decodes_discarded: u64,
    pub(crate) promoted_requests: u64,
    pub(crate) total_uploads_drained: u64,
    pub(crate) total_evictions: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingEntry {
    request: CoverRequest,
    viewport_order: u32,
}

impl PendingEntry {
    #[inline]
    fn sort_key(&self) -> (CoverPriority, u32, u32, u32) {
        (
            self.request.priority,
            self.request.distance_rows,
            self.viewport_order,
            self.request.app_id,
        )
    }
}

/// Coordinates viewport-driven cover prefetching, decode batching, budgeted GPU
/// uploads, and bounded LRU resident texture eviction.
#[derive(Debug)]
pub(crate) struct CoverPrefetchScheduler {
    max_resident_textures: usize,
    max_resident_bytes: usize,
    /// Latest desired viewport entries keyed by `app_id`.
    active_viewport: HashMap<u32, PendingEntry>,
    /// Uncached covers waiting to be dispatched to background decode workers.
    pending: HashMap<u32, PendingEntry>,
    /// Covers currently being decoded by background workers.
    in_flight: HashSet<u32>,
    /// Decoded covers waiting for a per-frame GPU texture upload slot.
    ready_for_upload: HashMap<u32, PendingEntry>,
    /// Resident GPU textures mapped to their monotonically increasing LRU tick.
    resident_ticks: HashMap<u32, u64>,
    /// Optional per-texture GPU byte footprint for byte-ceiling LRU enforcement.
    resident_bytes: HashMap<u32, usize>,
    /// Sum of `resident_bytes` values.
    total_resident_bytes: usize,
    /// Ordered index from LRU tick to `app_id` for O(log N) oldest-entry eviction.
    resident_order: BTreeMap<u64, u32>,
    /// Monotonic tick counter for LRU recency tracking.
    lru_tick: u64,
    /// Evicted resident texture IDs accumulated during `drain_uploads_within_budget`.
    pending_evictions: Vec<u32>,
    /// Reusable scratch map for `update_viewport_*` to avoid per-frame allocations at 120 Hz.
    scratch_desired: HashMap<u32, PendingEntry>,
    /// Reusable scratch vector for sorting/partitioning without per-frame allocations.
    scratch_entries: Vec<PendingEntry>,
    stats: SchedulerStats,
}

impl Default for CoverPrefetchScheduler {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RESIDENT_TEXTURES)
    }
}

impl CoverPrefetchScheduler {
    /// Creates a new scheduler with the given resident GPU texture capacity.
    pub(crate) fn new(max_resident_textures: usize) -> Self {
        Self::with_limits(max_resident_textures, DEFAULT_MAX_RESIDENT_BYTES)
    }

    /// Creates a new scheduler with explicit resident texture count and byte ceilings.
    pub(crate) fn with_limits(max_resident_textures: usize, max_resident_bytes: usize) -> Self {
        let cap = max_resident_textures.min(1024);
        Self {
            max_resident_textures,
            max_resident_bytes,
            active_viewport: HashMap::new(),
            pending: HashMap::new(),
            in_flight: HashSet::new(),
            ready_for_upload: HashMap::new(),
            resident_ticks: HashMap::with_capacity(cap),
            resident_bytes: HashMap::with_capacity(cap),
            total_resident_bytes: 0,
            resident_order: BTreeMap::new(),
            lru_tick: 0,
            pending_evictions: Vec::new(),
            scratch_desired: HashMap::new(),
            scratch_entries: Vec::new(),
            stats: SchedulerStats::default(),
        }
    }

    /// Updates the scheduler with the current viewport's visible, near-prefetch,
    /// and far-prefetch cover IDs.
    ///
    /// - Newly visible IDs are promoted immediately (both in pending decode and
    ///   ready-to-upload queues).
    /// - Stale off-screen pending requests and unuploaded decodes are cancelled
    ///   immediately when the user fast-scrolls away.
    /// - Already-resident textures are deduplicated and refreshed in the LRU.
    pub(crate) fn update_viewport(
        &mut self,
        visible_app_ids: &[u32],
        near_prefetch_ids: &[u32],
        far_prefetch_ids: &[u32],
    ) {
        self.update_viewport_tiered(visible_app_ids, near_prefetch_ids, far_prefetch_ids, &[]);
    }

    /// Updates the scheduler across all 4 priority tiers in strict order:
    /// visible tiles > next row > carousel > idle background prefetch.
    pub(crate) fn update_viewport_tiered(
        &mut self,
        visible_app_ids: &[u32],
        next_row_ids: &[u32],
        carousel_ids: &[u32],
        idle_ids: &[u32],
    ) {
        let total = visible_app_ids.len()
            + next_row_ids.len()
            + carousel_ids.len()
            + idle_ids.len();
        let iter = visible_app_ids
            .iter()
            .map(|&app_id| CoverRequest {
                app_id,
                priority: CoverPriority::Visible,
                distance_rows: 0,
            })
            .chain(next_row_ids.iter().map(|&app_id| CoverRequest {
                app_id,
                priority: CoverPriority::PrefetchNear,
                distance_rows: 1,
            }))
            .chain(carousel_ids.iter().map(|&app_id| CoverRequest {
                app_id,
                priority: CoverPriority::PrefetchFar,
                distance_rows: 2,
            }))
            .chain(idle_ids.iter().map(|&app_id| CoverRequest {
                app_id,
                priority: CoverPriority::Idle,
                distance_rows: 3,
            }));
        self.update_viewport_iter(iter, total);
    }

    /// Updates the scheduler using explicit [`CoverRequest`] descriptors with
    /// caller-supplied `distance_rows`.
    pub(crate) fn update_viewport_requests(&mut self, requests: &[CoverRequest]) {
        self.update_viewport_iter(requests.iter().copied(), requests.len());
    }

    fn update_viewport_iter<I>(&mut self, requests: I, capacity_hint: usize)
    where
        I: IntoIterator<Item = CoverRequest>,
    {
        // 1. Build deduplicated desired viewport map using reusable scratch storage;
        //    highest priority (and smallest row distance) wins when an app_id appears
        //    multiple times across tiers.
        let mut desired = std::mem::take(&mut self.scratch_desired);
        desired.clear();
        if desired.capacity() < capacity_hint {
            desired.reserve(capacity_hint - desired.capacity());
        }
        for (idx, req) in requests.into_iter().enumerate() {
            let order = u32::try_from(idx).unwrap_or(u32::MAX);
            desired
                .entry(req.app_id)
                .and_modify(|existing| {
                    if (req.priority, req.distance_rows)
                        < (existing.request.priority, existing.request.distance_rows)
                    {
                        *existing = PendingEntry {
                            request: req,
                            viewport_order: order,
                        };
                    }
                })
                .or_insert(PendingEntry {
                    request: req,
                    viewport_order: order,
                });
        }

        // 2. Refresh LRU recency for already-resident covers in reverse priority
        //    order (idle -> carousel -> next row -> visible) so visible covers stay hottest.
        let mut resident_in_view = std::mem::take(&mut self.scratch_entries);
        resident_in_view.clear();
        resident_in_view.extend(
            desired
                .values()
                .copied()
                .filter(|entry| self.resident_ticks.contains_key(&entry.request.app_id)),
        );
        resident_in_view.sort_unstable_by_key(|entry| Reverse(entry.sort_key()));
        for &entry in &resident_in_view {
            self.touch_resident(entry.request.app_id);
        }
        resident_in_view.clear();
        self.scratch_entries = resident_in_view;

        // 3. Cancel stale off-screen pending decode requests and ready uploads.
        let prev_pending_len = self.pending.len();
        self.pending.retain(|app_id, _| {
            desired.contains_key(app_id) && !self.resident_ticks.contains_key(app_id)
        });
        self.stats.cancelled_pending +=
            prev_pending_len.saturating_sub(self.pending.len()) as u64;

        let prev_ready_len = self.ready_for_upload.len();
        self.ready_for_upload.retain(|app_id, _| {
            desired.contains_key(app_id) && !self.resident_ticks.contains_key(app_id)
        });
        self.stats.cancelled_ready_uploads +=
            prev_ready_len.saturating_sub(self.ready_for_upload.len()) as u64;

        // 4. Promote existing queued entries and enqueue newly requested uncached IDs.
        for (&app_id, &entry) in &desired {
            if self.resident_ticks.contains_key(&app_id) {
                continue;
            }

            if let Some(ready) = self.ready_for_upload.get_mut(&app_id) {
                if entry.request.priority < ready.request.priority {
                    self.stats.promoted_requests += 1;
                }
                *ready = entry;
                continue;
            }

            if self.in_flight.contains(&app_id) {
                continue;
            }

            if let Some(pending) = self.pending.get_mut(&app_id) {
                if entry.request.priority < pending.request.priority {
                    self.stats.promoted_requests += 1;
                }
                *pending = entry;
            } else {
                self.pending.insert(app_id, entry);
            }
        }

        let mut prev_viewport = std::mem::replace(&mut self.active_viewport, desired);
        prev_viewport.clear();
        self.scratch_desired = prev_viewport;
    }

    /// Pops up to `max_workers` highest-priority uncached cover IDs for
    /// background decoding, marking them in-flight.
    pub(crate) fn pop_decode_batch(&mut self, max_workers: usize) -> Vec<u32> {
        if max_workers == 0 || self.pending.is_empty() {
            return Vec::new();
        }

        let mut candidates = std::mem::take(&mut self.scratch_entries);
        candidates.clear();
        candidates.extend(self.pending.values().copied());

        let count = max_workers.min(candidates.len());
        if count < candidates.len() {
            candidates.select_nth_unstable_by_key(count - 1, PendingEntry::sort_key);
            candidates[..count].sort_unstable_by_key(PendingEntry::sort_key);
        } else {
            candidates.sort_unstable_by_key(PendingEntry::sort_key);
        }

        let mut batch = Vec::with_capacity(count);
        for &entry in &candidates[..count] {
            let app_id = entry.request.app_id;
            self.pending.remove(&app_id);
            self.in_flight.insert(app_id);
            batch.push(app_id);
        }

        candidates.clear();
        self.scratch_entries = candidates;
        batch
    }

    /// Notifies the scheduler that background decoding completed for `app_id`.
    ///
    /// Returns `true` if the cover was queued for GPU upload, or `false` if it
    /// was discarded because the user scrolled away or it is already resident.
    pub(crate) fn mark_decoded(&mut self, app_id: u32) -> bool {
        self.in_flight.remove(&app_id);

        if self.resident_ticks.contains_key(&app_id) {
            return false;
        }

        if let Some(&entry) = self.active_viewport.get(&app_id) {
            self.pending.remove(&app_id);
            self.ready_for_upload.insert(app_id, entry);
            true
        } else {
            self.stats.stale_decodes_discarded += 1;
            false
        }
    }

    /// Notifies the scheduler that background decoding failed or was aborted for
    /// `app_id`, releasing its in-flight slot.
    pub(crate) fn mark_decode_failed(&mut self, app_id: u32) {
        self.in_flight.remove(&app_id);
    }

    /// Drains ready-to-upload cover IDs in priority order while strictly
    /// enforcing both `max_uploads_per_frame` and `max_upload_budget_us`.
    ///
    /// `elapsed_us_fn` is queried before each upload slot so GPU uploads never
    /// overrun the frame budget. Drained IDs are promoted into the bounded LRU
    /// resident set; call [`Self::drain_evictions`] to retrieve any evicted IDs
    /// whose GPU textures should be released.
    pub(crate) fn drain_uploads_within_budget<F>(
        &mut self,
        budget: FrameUploadBudget,
        mut elapsed_us_fn: F,
    ) -> Vec<u32>
    where
        F: FnMut() -> u64,
    {
        if budget.max_uploads_per_frame == 0 || self.ready_for_upload.is_empty() {
            return Vec::new();
        }

        let mut candidates = std::mem::take(&mut self.scratch_entries);
        candidates.clear();
        candidates.extend(self.ready_for_upload.values().copied());

        let count = budget.max_uploads_per_frame.min(candidates.len());
        if count < candidates.len() {
            candidates.select_nth_unstable_by_key(count - 1, PendingEntry::sort_key);
            candidates[..count].sort_unstable_by_key(PendingEntry::sort_key);
        } else {
            candidates.sort_unstable_by_key(PendingEntry::sort_key);
        }

        let mut drained = Vec::with_capacity(count);
        for &entry in &candidates[..count] {
            if entry.request.priority > CoverPriority::Visible && self.would_evict_visible_tile() {
                break;
            }
            if elapsed_us_fn() >= budget.max_upload_budget_us {
                break;
            }

            let app_id = entry.request.app_id;
            self.ready_for_upload.remove(&app_id);
            let evicted = self.insert_resident_with_bytes(app_id, 0);
            self.pending_evictions.extend(evicted);
            drained.push(app_id);
        }

        candidates.clear();
        self.scratch_entries = candidates;
        self.stats.total_uploads_drained += drained.len() as u64;
        drained
    }

    /// Marks `app_id` as resident in the bounded LRU set (refreshing recency if
    /// already resident) and returns any evicted cover IDs for GPU release.
    pub(crate) fn mark_resident(&mut self, app_id: u32) -> Vec<u32> {
        self.mark_resident_with_bytes(app_id, 0)
    }

    /// Marks `app_id` as resident with an explicit GPU byte footprint, enforcing
    /// both `max_resident_textures` and `max_resident_bytes` deterministically.
    pub(crate) fn mark_resident_with_bytes(&mut self, app_id: u32, byte_size: usize) -> Vec<u32> {
        self.pending.remove(&app_id);
        self.in_flight.remove(&app_id);
        self.ready_for_upload.remove(&app_id);
        self.insert_resident_with_bytes(app_id, byte_size)
    }

    /// Drains and returns resident cover IDs evicted during prior budgeted
    /// upload operations so the caller can release their GPU textures.
    ///
    /// Deduplicates IDs in deterministic FIFO eviction order and filters out
    /// any ID that has since become resident again.
    pub(crate) fn drain_evictions(&mut self) -> Vec<u32> {
        if self.pending_evictions.is_empty() {
            return Vec::new();
        }
        let mut seen = HashSet::with_capacity(self.pending_evictions.len());
        let mut out = Vec::with_capacity(self.pending_evictions.len());
        for id in self.pending_evictions.drain(..) {
            if !self.resident_ticks.contains_key(&id) && seen.insert(id) {
                out.push(id);
            }
        }
        out
    }

    /// Explicitly removes `app_id` from the resident set (e.g., on texture
    /// invalidation). Returns `true` if it was resident.
    pub(crate) fn remove_resident(&mut self, app_id: u32) -> bool {
        if let Some(tick) = self.resident_ticks.remove(&app_id) {
            self.resident_order.remove(&tick);
            if let Some(bytes) = self.resident_bytes.remove(&app_id) {
                self.total_resident_bytes = self.total_resident_bytes.saturating_sub(bytes);
            }
            true
        } else {
            false
        }
    }

    /// Clears active viewport, pending decode, and ready-to-upload queues while
    /// keeping resident GPU textures cached.
    pub(crate) fn clear_queues(&mut self) {
        self.stats.cancelled_pending += self.pending.len() as u64;
        self.stats.cancelled_ready_uploads += self.ready_for_upload.len() as u64;
        self.active_viewport.clear();
        self.pending.clear();
        self.ready_for_upload.clear();
    }

    /// Cancels all queued prefetch/upload work and releases all tracked resident
    /// cover textures for game launch, returning evicted IDs in deterministic LRU order.
    pub(crate) fn trim_for_game_launch(&mut self) -> Vec<u32> {
        self.clear_queues();
        let evicted: Vec<u32> = self.resident_order.values().copied().collect();
        self.resident_ticks.clear();
        self.resident_order.clear();
        self.resident_bytes.clear();
        self.total_resident_bytes = 0;
        self.pending_evictions.clear();
        self.stats.total_evictions += evicted.len() as u64;
        evicted
    }

    pub(crate) fn is_resident(&self, app_id: u32) -> bool {
        self.resident_ticks.contains_key(&app_id)
    }

    pub(crate) fn resident_len(&self) -> usize {
        self.resident_ticks.len()
    }

    pub(crate) fn max_resident_textures(&self) -> usize {
        self.max_resident_textures
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        self.total_resident_bytes
    }

    pub(crate) fn max_resident_bytes(&self) -> usize {
        self.max_resident_bytes
    }

    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    pub(crate) fn ready_upload_len(&self) -> usize {
        self.ready_for_upload.len()
    }

    pub(crate) fn pending_request(&self, app_id: u32) -> Option<CoverRequest> {
        self.pending.get(&app_id).map(|entry| entry.request)
    }

    pub(crate) fn stats(&self) -> SchedulerStats {
        self.stats
    }

    fn next_lru_tick(&mut self) -> u64 {
        if self.lru_tick == u64::MAX {
            let ordered: Vec<u32> = self.resident_order.values().copied().collect();
            self.resident_order.clear();
            let mut next = 0u64;
            for id in ordered {
                next += 1;
                self.resident_order.insert(next, id);
                self.resident_ticks.insert(id, next);
            }
            self.lru_tick = next;
        }
        self.lru_tick += 1;
        self.lru_tick
    }

    fn touch_resident(&mut self, app_id: u32) {
        if !self.resident_ticks.contains_key(&app_id) {
            return;
        }
        let next = self.next_lru_tick();
        if let Some(prev) = self.resident_ticks.insert(app_id, next) {
            self.resident_order.remove(&prev);
        }
        self.resident_order.insert(next, app_id);
    }

    fn would_evict_visible_tile(&self) -> bool {
        if self.max_resident_textures == 0 || self.resident_ticks.len() < self.max_resident_textures
        {
            return false;
        }
        self.resident_order
            .first_key_value()
            .and_then(|(_, oldest_id)| self.active_viewport.get(oldest_id))
            .is_some_and(|entry| entry.request.priority == CoverPriority::Visible)
    }

    fn insert_resident_with_bytes(&mut self, app_id: u32, byte_size: usize) -> Vec<u32> {
        if self.max_resident_textures == 0 || (byte_size > 0 && self.max_resident_bytes == 0) {
            return Vec::new();
        }

        if self.resident_ticks.contains_key(&app_id) {
            let prev = self.resident_bytes.insert(app_id, byte_size).unwrap_or(0);
            self.total_resident_bytes = self
                .total_resident_bytes
                .saturating_sub(prev)
                .saturating_add(byte_size);
            self.touch_resident(app_id);
        } else {
            let tick = self.next_lru_tick();
            self.resident_ticks.insert(app_id, tick);
            self.resident_order.insert(tick, app_id);
            self.resident_bytes.insert(app_id, byte_size);
            self.total_resident_bytes = self.total_resident_bytes.saturating_add(byte_size);
        }

        let mut evicted = Vec::new();
        while self.resident_ticks.len() > self.max_resident_textures
            || (self.total_resident_bytes > self.max_resident_bytes && self.resident_ticks.len() > 1)
        {
            if let Some((_oldest_tick, oldest_id)) = self.resident_order.pop_first() {
                self.resident_ticks.remove(&oldest_id);
                if let Some(bytes) = self.resident_bytes.remove(&oldest_id) {
                    self.total_resident_bytes = self.total_resident_bytes.saturating_sub(bytes);
                }
                evicted.push(oldest_id);
            } else {
                break;
            }
        }

        self.stats.total_evictions += evicted.len() as u64;
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_targets_120hz_headroom() {
        let budget = FrameUploadBudget::default();
        assert_eq!(budget.max_uploads_per_frame, 4);
        assert_eq!(budget.max_upload_budget_us, 1_800);

        let scheduler = CoverPrefetchScheduler::default();
        assert_eq!(scheduler.max_resident_textures(), 256);
    }

    #[test]
    fn priority_ordering_visible_beats_prefetch() {
        let mut scheduler = CoverPrefetchScheduler::default();
        scheduler.update_viewport(&[101, 102], &[201, 202], &[301, 302]);

        let first = scheduler.pop_decode_batch(3);
        assert_eq!(first, vec![101, 102, 201]);

        let second = scheduler.pop_decode_batch(3);
        assert_eq!(second, vec![202, 301, 302]);

        // Even if far/near decodes finish before visible, upload draining
        // must still prioritize visible covers first.
        assert!(scheduler.mark_decoded(302));
        assert!(scheduler.mark_decoded(201));
        assert!(scheduler.mark_decoded(102));
        assert!(scheduler.mark_decoded(101));

        let uploaded = scheduler.drain_uploads_within_budget(
            FrameUploadBudget {
                max_uploads_per_frame: 3,
                max_upload_budget_us: 1_800,
            },
            || 0,
        );
        assert_eq!(uploaded, vec![101, 102, 201]);
        assert_eq!(scheduler.ready_upload_len(), 1);
    }

    #[test]
    fn promotion_on_scroll_upgrades_pending_and_ready_uploads() {
        let mut scheduler = CoverPrefetchScheduler::default();
        scheduler.update_viewport(&[1], &[2], &[3, 4]);

        // Pop 1 (visible) and 2 (near); 3 and 4 remain pending as PrefetchFar.
        assert_eq!(scheduler.pop_decode_batch(2), vec![1, 2]);
        assert!(scheduler.mark_decoded(2));
        assert_eq!(
            scheduler.pending_request(4).map(|r| r.priority),
            Some(CoverPriority::PrefetchFar)
        );

        // User scrolls so 4 becomes visible and 2 becomes visible while 1 stays visible.
        scheduler.update_viewport(&[4, 2], &[1], &[]);

        // 4 was promoted immediately to Visible and pops ahead of anything else.
        assert_eq!(
            scheduler.pending_request(4).map(|r| r.priority),
            Some(CoverPriority::Visible)
        );
        assert_eq!(scheduler.pop_decode_batch(1), vec![4]);
        // 3 scrolled off-screen and was cancelled.
        assert_eq!(scheduler.pending_len(), 0);
        assert_eq!(scheduler.stats().cancelled_pending, 1);
        assert!(scheduler.stats().promoted_requests >= 2);
    }

    #[test]
    fn deduplicates_resident_and_overlapping_viewport_tiers() {
        let mut scheduler = CoverPrefetchScheduler::default();
        assert!(scheduler.mark_resident(10).is_empty());

        // 10 is already resident; 20 appears in all three tiers and must be
        // deduplicated at Visible priority.
        scheduler.update_viewport(&[10, 20], &[20, 30], &[10, 20, 30, 40]);

        assert_eq!(scheduler.pending_len(), 3);
        assert_eq!(
            scheduler.pending_request(20),
            Some(CoverRequest {
                app_id: 20,
                priority: CoverPriority::Visible,
                distance_rows: 0,
            })
        );
        assert_eq!(scheduler.pop_decode_batch(10), vec![20, 30, 40]);
    }

    #[test]
    fn fast_scroll_13569_library_cancels_stale_pending_and_inflight_work() {
        const LIBRARY_SIZE: u32 = 13_569;
        const COLS: u32 = 6;
        const VISIBLE_COUNT: u32 = 18;
        const NEAR_COUNT: u32 = 18;
        const FAR_COUNT: u32 = 36;

        let mut scheduler = CoverPrefetchScheduler::default();
        let slice_ids = |start: u32, count: u32| -> Vec<u32> {
            (start..start.saturating_add(count))
                .filter(|id| (1..=LIBRARY_SIZE).contains(id))
                .collect()
        };

        // Frame 1: start at top of 13,569-game library.
        let v0 = slice_ids(1, VISIBLE_COUNT);
        let n0 = slice_ids(1 + VISIBLE_COUNT, NEAR_COUNT);
        let f0 = slice_ids(1 + VISIBLE_COUNT + NEAR_COUNT, FAR_COUNT);
        scheduler.update_viewport(&v0, &n0, &f0);
        assert_eq!(scheduler.pending_len(), 72);

        // Dispatch 4 decode workers from top of library.
        let top_inflight = scheduler.pop_decode_batch(4);
        assert_eq!(top_inflight, vec![1, 2, 3, 4]);

        // Simulate rapid fast-scrolling across the entire 13,569-game catalog
        // in 100-row jumps without waiting for decodes to finish.
        let mut cursor = 1 + COLS * 100;
        while cursor + VISIBLE_COUNT <= LIBRARY_SIZE {
            let v = slice_ids(cursor, VISIBLE_COUNT);
            let n = slice_ids(cursor + VISIBLE_COUNT, NEAR_COUNT);
            let f = slice_ids(cursor + VISIBLE_COUNT + NEAR_COUNT, FAR_COUNT);
            scheduler.update_viewport(&v, &n, &f);
            assert!(
                scheduler.pending_len() <= (VISIBLE_COUNT + NEAR_COUNT + FAR_COUNT) as usize,
                "stale pending requests must be cancelled on every scroll jump"
            );
            cursor += COLS * 100;
        }

        // Settle at the very bottom of the 13,569-game library.
        let bottom_start = LIBRARY_SIZE - VISIBLE_COUNT + 1;
        let v_end = slice_ids(bottom_start, VISIBLE_COUNT);
        let n_end = slice_ids(bottom_start - NEAR_COUNT, NEAR_COUNT);
        let f_end = slice_ids(bottom_start - NEAR_COUNT - FAR_COUNT, FAR_COUNT);
        scheduler.update_viewport(&v_end, &n_end, &f_end);

        // Old in-flight decodes from the top of the library complete late and
        // must be discarded instead of consuming GPU upload budget.
        for stale_id in top_inflight {
            assert!(!scheduler.mark_decoded(stale_id));
        }
        assert_eq!(scheduler.ready_upload_len(), 0);
        assert_eq!(scheduler.stats().stale_decodes_discarded, 4);
        assert!(scheduler.stats().cancelled_pending > 1_000);

        // Next decode batch immediately serves the settled bottom viewport.
        let settled_batch = scheduler.pop_decode_batch(4);
        assert_eq!(settled_batch, v_end[..4].to_vec());
    }

    #[test]
    fn strict_per_frame_upload_budget_caps_count_and_microseconds() {
        let mut scheduler = CoverPrefetchScheduler::default();
        let ids: Vec<u32> = (1..=10).collect();
        scheduler.update_viewport(&ids, &[], &[]);

        let batch = scheduler.pop_decode_batch(10);
        for id in batch {
            assert!(scheduler.mark_decoded(id));
        }
        assert_eq!(scheduler.ready_upload_len(), 10);

        // Case 1: Time budget exhausted before any upload -> 0 uploads.
        let zero_frame = scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || {
            DEFAULT_MAX_UPLOAD_BUDGET_US
        });
        assert!(zero_frame.is_empty());
        assert_eq!(scheduler.ready_upload_len(), 10);

        // Case 2: Elapsed time advances by 700 us per check (0, 700, 1400 < 1800;
        // 4th check at 2100 us >= 1800 us stops before the 4th upload).
        let mut elapsed_us = 0u64;
        let time_capped =
            scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || {
                let current = elapsed_us;
                elapsed_us += 700;
                current
            });
        assert_eq!(time_capped, vec![1, 2, 3]);
        assert_eq!(scheduler.ready_upload_len(), 7);

        // Case 3: Plenty of time budget, so max_uploads_per_frame (4) caps it.
        let count_capped =
            scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 50);
        assert_eq!(count_capped, vec![4, 5, 6, 7]);
        assert_eq!(scheduler.ready_upload_len(), 3);

        // Case 4: Remaining 3 upload on next frame.
        let final_frame =
            scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 50);
        assert_eq!(final_frame, vec![8, 9, 10]);
        assert_eq!(scheduler.ready_upload_len(), 0);
        assert_eq!(scheduler.resident_len(), 10);
    }

    #[test]
    fn bounded_lru_evicts_least_recently_used_and_preserves_visible() {
        let mut scheduler = CoverPrefetchScheduler::new(4);

        // Fill capacity with 1, 2, 3, 4 (1 is oldest, 4 is newest).
        for id in 1..=4 {
            assert!(scheduler.mark_resident(id).is_empty());
        }
        assert_eq!(scheduler.resident_len(), 4);

        // Viewport marks 1 as Visible and 2 as PrefetchNear, refreshing them
        // so 3 becomes the oldest resident texture.
        scheduler.update_viewport(&[1, 5], &[2], &[]);
        assert_eq!(scheduler.pop_decode_batch(4), vec![5]);
        assert!(scheduler.mark_decoded(5));

        let uploaded = scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 0);
        assert_eq!(uploaded, vec![5]);

        let evicted = scheduler.drain_evictions();
        assert_eq!(evicted, vec![3]);
        assert!(!scheduler.is_resident(3));
        assert!(scheduler.is_resident(1));
        assert!(scheduler.is_resident(2));
        assert!(scheduler.is_resident(4));
        assert!(scheduler.is_resident(5));
        assert_eq!(scheduler.resident_len(), 4);

        // Adding 6 directly via mark_resident evicts 4 (now oldest).
        let evicted2 = scheduler.mark_resident(6);
        assert_eq!(evicted2, vec![4]);
        assert!(!scheduler.is_resident(4));
        assert!(scheduler.is_resident(6));
        assert_eq!(scheduler.resident_len(), 4);
    }

    #[test]
    fn default_256_resident_cap_bounds_memory_over_large_scroll() {
        let mut scheduler = CoverPrefetchScheduler::default();
        let mut total_evicted = 0usize;

        for id in 1..=600u32 {
            let evicted = scheduler.mark_resident(id);
            total_evicted += evicted.len();
            assert!(scheduler.resident_len() <= DEFAULT_MAX_RESIDENT_TEXTURES);
        }

        assert_eq!(scheduler.resident_len(), DEFAULT_MAX_RESIDENT_TEXTURES);
        assert_eq!(total_evicted, 600 - DEFAULT_MAX_RESIDENT_TEXTURES);
        // Oldest entries (1..=344) were evicted; newest (345..=600) remain resident.
        assert!(!scheduler.is_resident(1));
        assert!(!scheduler.is_resident(344));
        assert!(scheduler.is_resident(345));
        assert!(scheduler.is_resident(600));
    }

    #[test]
    fn four_tier_priority_ordering_visible_next_row_carousel_idle_and_dedup() {
        let mut scheduler = CoverPrefetchScheduler::default();
        // Overlap across all 4 tiers: 10 appears in all 4 (must win as Visible),
        // 20 appears in next_row + carousel + idle (must win as PrefetchNear),
        // 30 appears in carousel + idle (must win as PrefetchFar).
        scheduler.update_viewport_tiered(
            &[10, 11],
            &[10, 20, 21],
            &[10, 20, 30, 31],
            &[10, 20, 30, 40, 41],
        );

        assert_eq!(scheduler.pending_len(), 8);
        assert_eq!(scheduler.pending_request(10).map(|r| r.priority), Some(CoverPriority::Visible));
        assert_eq!(scheduler.pending_request(20).map(|r| r.priority), Some(CoverPriority::PrefetchNear));
        assert_eq!(scheduler.pending_request(30).map(|r| r.priority), Some(CoverPriority::PrefetchFar));
        assert_eq!(scheduler.pending_request(40).map(|r| r.priority), Some(CoverPriority::Idle));

        let order = scheduler.pop_decode_batch(16);
        assert_eq!(order, vec![10, 11, 20, 21, 30, 31, 40, 41]);

        // Even if idle decodes finish first, uploads drain strictly visible > next row > carousel > idle.
        for &id in order.iter().rev() {
            assert!(scheduler.mark_decoded(id));
        }
        let batch1 = scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 0);
        let batch2 = scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 0);
        assert_eq!(batch1, vec![10, 11, 20, 21]);
        assert_eq!(batch2, vec![30, 31, 40, 41]);
    }

    #[test]
    fn byte_ceiling_evicts_deterministically_and_protects_visible_from_prefetch_thrash() {
        // 1 MiB ceiling with up to 16 entries.
        let mut scheduler = CoverPrefetchScheduler::with_limits(16, 1024 * 1024);
        for id in 1..=4u32 {
            assert!(scheduler.mark_resident_with_bytes(id, 256 * 1024).is_empty());
        }
        assert_eq!(scheduler.resident_bytes(), 1024 * 1024);

        // Inserting a 512 KiB cover deterministically evicts oldest 1 and 2 (512 KiB freed).
        let evicted = scheduler.mark_resident_with_bytes(5, 512 * 1024);
        assert_eq!(evicted, vec![1, 2]);
        assert_eq!(scheduler.resident_bytes(), 1024 * 1024);
        assert_eq!(scheduler.resident_len(), 3);

        // Tight count cap = 2 where both resident slots are Visible: a ready PrefetchNear
        // upload must NOT evict a currently Visible tile.
        let mut tight = CoverPrefetchScheduler::new(2);
        assert!(tight.mark_resident(10).is_empty());
        assert!(tight.mark_resident(11).is_empty());
        tight.update_viewport_tiered(&[10, 11], &[12], &[], &[]);
        assert_eq!(tight.pop_decode_batch(2), vec![12]);
        assert!(tight.mark_decoded(12));
        let uploaded = tight.drain_uploads_within_budget(FrameUploadBudget::default(), || 0);
        assert!(uploaded.is_empty());
        assert!(tight.is_resident(10));
        assert!(tight.is_resident(11));
    }

    #[test]
    fn drain_evictions_filters_re_resident_ids_and_trim_for_game_launch_is_safe() {
        let mut scheduler = CoverPrefetchScheduler::new(2);
        assert!(scheduler.mark_resident(1).is_empty());
        assert!(scheduler.mark_resident(2).is_empty());

        // Upload 3 via budget path -> evicts 1 into pending_evictions.
        scheduler.update_viewport(&[3], &[], &[]);
        assert_eq!(scheduler.pop_decode_batch(1), vec![3]);
        assert!(scheduler.mark_decoded(3));
        assert_eq!(
            scheduler.drain_uploads_within_budget(FrameUploadBudget::default(), || 0),
            vec![3]
        );

        // Before drain_evictions(), 1 becomes resident again (evicting 2).
        let direct_evicted = scheduler.mark_resident(1);
        assert_eq!(direct_evicted, vec![2]);
        // drain_evictions() must NOT report 1 since 1 is currently resident again.
        assert!(scheduler.drain_evictions().is_empty());

        // Queue pending + in-flight work, then trim for game launch.
        scheduler.update_viewport_tiered(&[10], &[11], &[12], &[13]);
        let inflight = scheduler.pop_decode_batch(1);
        assert_eq!(inflight, vec![10]);

        let released = scheduler.trim_for_game_launch();
        // Deterministic LRU order: 3 was older than 1.
        assert_eq!(released, vec![3, 1]);
        assert_eq!(scheduler.resident_len(), 0);
        assert_eq!(scheduler.resident_bytes(), 0);
        assert_eq!(scheduler.pending_len(), 0);
        assert_eq!(scheduler.ready_upload_len(), 0);
        // Late in-flight decode after game launch trim is discarded cleanly.
        assert!(!scheduler.mark_decoded(10));
        assert_eq!(scheduler.ready_upload_len(), 0);
    }

    #[test]
    fn deduplicates_13569_game_catalog_across_four_tiers() {
        let mut scheduler = CoverPrefetchScheduler::default();
        let visible: Vec<u32> = (1..=18).collect();
        let next_row: Vec<u32> = (13..=36).collect();
        let carousel: Vec<u32> = (1..=60).collect();
        let idle: Vec<u32> = (1..=13_569).collect();

        scheduler.update_viewport_tiered(&visible, &next_row, &carousel, &idle);
        assert_eq!(scheduler.pending_len(), 13_569);
        assert_eq!(scheduler.pop_decode_batch(DEFAULT_MAX_UPLOADS_PER_FRAME), vec![1, 2, 3, 4]);
    }
}
