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

/// Scheduling priority for a cover texture request.
///
/// Lower discriminant values represent higher priority so standard `Ord`
/// naturally orders `Visible` ahead of `PrefetchNear` and `PrefetchFar`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub(crate) enum CoverPriority {
    Visible = 0,
    PrefetchNear = 1,
    PrefetchFar = 2,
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
    /// Ordered index from LRU tick to `app_id` for O(log N) oldest-entry eviction.
    resident_order: BTreeMap<u64, u32>,
    /// Monotonic tick counter for LRU recency tracking.
    lru_tick: u64,
    /// Evicted resident texture IDs accumulated during `drain_uploads_within_budget`.
    pending_evictions: Vec<u32>,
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
        Self {
            max_resident_textures,
            active_viewport: HashMap::new(),
            pending: HashMap::new(),
            in_flight: HashSet::new(),
            ready_for_upload: HashMap::new(),
            resident_ticks: HashMap::with_capacity(max_resident_textures.min(1024)),
            resident_order: BTreeMap::new(),
            lru_tick: 0,
            pending_evictions: Vec::new(),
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
        let total = visible_app_ids.len() + near_prefetch_ids.len() + far_prefetch_ids.len();
        let mut requests = Vec::with_capacity(total);

        for &app_id in visible_app_ids {
            requests.push(CoverRequest {
                app_id,
                priority: CoverPriority::Visible,
                distance_rows: 0,
            });
        }
        for &app_id in near_prefetch_ids {
            requests.push(CoverRequest {
                app_id,
                priority: CoverPriority::PrefetchNear,
                distance_rows: 1,
            });
        }
        for &app_id in far_prefetch_ids {
            requests.push(CoverRequest {
                app_id,
                priority: CoverPriority::PrefetchFar,
                distance_rows: 2,
            });
        }

        self.update_viewport_requests(&requests);
    }

    /// Updates the scheduler using explicit [`CoverRequest`] descriptors with
    /// caller-supplied `distance_rows`.
    pub(crate) fn update_viewport_requests(&mut self, requests: &[CoverRequest]) {
        // 1. Build deduplicated desired viewport map; highest priority (and
        //    smallest row distance) wins when an app_id appears multiple times.
        let mut desired: HashMap<u32, PendingEntry> = HashMap::with_capacity(requests.len());
        for (idx, &req) in requests.iter().enumerate() {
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
        //    order (far -> near -> visible) so visible covers stay hottest.
        let mut resident_in_view: Vec<PendingEntry> = desired
            .values()
            .copied()
            .filter(|entry| self.resident_ticks.contains_key(&entry.request.app_id))
            .collect();
        resident_in_view.sort_unstable_by_key(|entry| Reverse(entry.sort_key()));
        for entry in resident_in_view {
            self.touch_resident(entry.request.app_id);
        }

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

        self.active_viewport = desired;
    }

    /// Pops up to `max_workers` highest-priority uncached cover IDs for
    /// background decoding, marking them in-flight.
    pub(crate) fn pop_decode_batch(&mut self, max_workers: usize) -> Vec<u32> {
        if max_workers == 0 || self.pending.is_empty() {
            return Vec::new();
        }

        let mut candidates: Vec<PendingEntry> = self.pending.values().copied().collect();
        candidates.sort_unstable_by_key(PendingEntry::sort_key);

        let count = max_workers.min(candidates.len());
        let mut batch = Vec::with_capacity(count);
        for entry in candidates.into_iter().take(count) {
            let app_id = entry.request.app_id;
            self.pending.remove(&app_id);
            self.in_flight.insert(app_id);
            batch.push(app_id);
        }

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

        let mut candidates: Vec<PendingEntry> = self.ready_for_upload.values().copied().collect();
        candidates.sort_unstable_by_key(PendingEntry::sort_key);

        let mut drained = Vec::with_capacity(budget.max_uploads_per_frame.min(candidates.len()));
        for entry in candidates {
            if drained.len() >= budget.max_uploads_per_frame {
                break;
            }
            if elapsed_us_fn() >= budget.max_upload_budget_us {
                break;
            }

            let app_id = entry.request.app_id;
            self.ready_for_upload.remove(&app_id);
            let evicted = self.insert_resident(app_id);
            self.pending_evictions.extend(evicted);
            drained.push(app_id);
        }

        self.stats.total_uploads_drained += drained.len() as u64;
        drained
    }

    /// Marks `app_id` as resident in the bounded LRU set (refreshing recency if
    /// already resident) and returns any evicted cover IDs for GPU release.
    pub(crate) fn mark_resident(&mut self, app_id: u32) -> Vec<u32> {
        self.pending.remove(&app_id);
        self.in_flight.remove(&app_id);
        self.ready_for_upload.remove(&app_id);
        self.insert_resident(app_id)
    }

    /// Drains and returns resident cover IDs evicted during prior budgeted
    /// upload operations so the caller can release their GPU textures.
    pub(crate) fn drain_evictions(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.pending_evictions)
    }

    /// Explicitly removes `app_id` from the resident set (e.g., on texture
    /// invalidation). Returns `true` if it was resident.
    pub(crate) fn remove_resident(&mut self, app_id: u32) -> bool {
        if let Some(tick) = self.resident_ticks.remove(&app_id) {
            self.resident_order.remove(&tick);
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

    pub(crate) fn is_resident(&self, app_id: u32) -> bool {
        self.resident_ticks.contains_key(&app_id)
    }

    pub(crate) fn resident_len(&self) -> usize {
        self.resident_ticks.len()
    }

    pub(crate) fn max_resident_textures(&self) -> usize {
        self.max_resident_textures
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

    fn touch_resident(&mut self, app_id: u32) {
        if let Some(old_tick) = self.resident_ticks.get_mut(&app_id) {
            let prev = *old_tick;
            self.lru_tick += 1;
            let next = self.lru_tick;
            *old_tick = next;
            self.resident_order.remove(&prev);
            self.resident_order.insert(next, app_id);
        }
    }

    fn insert_resident(&mut self, app_id: u32) -> Vec<u32> {
        if self.max_resident_textures == 0 {
            return Vec::new();
        }

        if self.resident_ticks.contains_key(&app_id) {
            self.touch_resident(app_id);
            return Vec::new();
        }

        self.lru_tick += 1;
        let tick = self.lru_tick;
        self.resident_ticks.insert(app_id, tick);
        self.resident_order.insert(tick, app_id);

        let mut evicted = Vec::new();
        while self.resident_ticks.len() > self.max_resident_textures {
            if let Some((_oldest_tick, oldest_id)) = self.resident_order.pop_first() {
                self.resident_ticks.remove(&oldest_id);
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
}
