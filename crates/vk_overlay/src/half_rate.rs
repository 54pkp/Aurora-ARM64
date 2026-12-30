//! Narrow managed-game Vulkan KHR fragment shading rate path.
//!
//! Never alter the application's device, pipeline, or submit parameters.
//! A private compatible pipeline is bound only around a proved direct draw.
//! A recording already containing that draw cannot be rewritten on revoke:
//! the control plane must use the next managed launch for guaranteed rollback.
#![allow(dead_code)]

use crate::layer::half_rate_next as next;
use crate::vk_abi::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::{LazyLock, Mutex, MutexGuard};

const SAMPLE_1: u32 = 1;
const MAX_QUERY_COUNT: u32 = 256;
const MAX_PIPELINE_OBSERVATIONS: usize = 2048;
use crate::wire::HalfRateReason as Reason;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HalfRatePermit {
    pub connection_generation: u64,
    pub launch_generation: u64,
    pub output_generation: u64,
    pub request_id: u64,
    /// Native Wayland present_source, not a raw handle.
    pub chain_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HalfRateAdmission {
    /// Request installed, but no draw/submit/present proof yet.
    Armed,
    StaleOrUnknownChain,
    Unsupported,
    /// Prior effective recordings cannot be undone in-place.
    NextLaunchRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HalfRateEvidence {
    pub permit: HalfRatePermit,
    pub submit_sequence: u64,
    pub image_index: u32,
    pub fragment_width: u32,
    pub fragment_height: u32,
    /// Counts injected draws recorded in the correlated command buffers, not pixels or GPU time.
    pub covered_draws: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HalfRateCapability {
    pub chain_generation: u64,
    pub reported_2x1_sample_mask: u32,
    pub reported_1x2_sample_mask: u32,
    /// This implementation admits only direct, single-sample color rendering.
    pub supported: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rate(u32, u32);

#[derive(Clone, Copy, Debug, Default)]
struct Rates {
    horizontal: u32,
    vertical: u32,
}
impl Rates {
    fn choose(self, samples: u32) -> Option<Rate> {
        if !samples.is_power_of_two() || samples > 64 {
            return None;
        }
        if self.horizontal & samples != 0 {
            Some(Rate(2, 1))
        } else if self.vertical & samples != 0 {
            Some(Rate(1, 2))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Target {
    chain: u64,
    image_index: u32,
    format: i32,
}
#[derive(Clone, Copy, Debug)]
struct Chain {
    generation: u64,
    surface: (usize, VkSurfaceKHR),
    format: i32,
    targets_known: bool,
}
#[derive(Clone, Copy, Debug)]
struct Variant {
    pipeline: VkPipeline,
    rate: Rate,
    format: i32,
    permit: HalfRatePermit,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DrawProof {
    permit: HalfRatePermit,
    target: Target,
    rate: Rate,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Coverage {
    proof: DrawProof,
    count: u32,
}
#[derive(Clone, Copy)]
struct Submission {
    queue: usize,
    sequence: u64,
    coverage: Coverage,
}

// Snapshot taken before entering the driver; no registry lock crosses a driver call.
// Other queues can finish a present while an older submit callback is still in the driver.
#[derive(Clone, Copy)]
pub(super) struct FrameMark {
    present_epoch: u64,
    last_submit: u64,
}

#[derive(Default)]
struct Command {
    pool: VkCommandPool,
    recording: bool,
    ready: bool,
    target: Option<Target>,
    pipeline: VkPipeline,
    covered: Option<Coverage>,
    mixed: bool,
}
impl Command {
    fn reset(&mut self) {
        *self = Self {
            pool: self.pool,
            ..Self::default()
        };
    }

    fn stamp(&mut self, proof: DrawProof) {
        if self.mixed {
            return;
        }
        match self.covered.as_mut() {
            Some(c) if c.proof == proof => c.count = c.count.saturating_add(1),
            Some(_) => {
                self.mixed = true;
                self.covered = None;
            }
            None => self.covered = Some(Coverage { proof, count: 1 }),
        }
    }
}

#[derive(Default)]
struct State {
    instances: HashMap<usize, usize>,
    rates: HashMap<usize, Rates>,
    chains: HashMap<(usize, VkSwapchainKHR), Chain>,
    images: HashMap<(usize, VkImage), Target>,
    views: HashMap<(usize, VkImageView), Target>,
    shaders: HashSet<(usize, VkShaderModule)>,
    variants: HashMap<(usize, VkPipeline), Variant>,
    // Bounded value-only lifecycle observations. No borrowed create info,
    // shader pointers, labels or replayable pipeline recipes.
    observed: HashMap<(usize, VkPipeline), (i32, Option<HalfRatePermit>)>,
    observation_overflow: HashSet<usize>,
    feature_disabled: HashSet<usize>,
    application_vrs: HashSet<usize>,
    commands: HashMap<(usize, usize), Command>,
    binaries: HashSet<(usize, VkSemaphore)>,
    permits: HashMap<u64, HalfRatePermit>,
    // An alternate was selected at the last pre-bind gate, before a driver call
    // that may race with withdrawal. Arming or creating a variant alone is reversible.
    started_recording: HashSet<u64>,
    retired_permits: HashSet<u64>,
    retired_launches: HashSet<u64>,
    signals: HashMap<(usize, VkSemaphore), Submission>,
    evidence: VecDeque<HalfRateEvidence>,
    // Keep the most recent proved frame for the transport's final scope check,
    // even after the polling worker drains the outbound receipt.
    current_samples: HashMap<u64, u64>,
    next_submit: u64,
    present_epochs: HashMap<usize, u64>,
    next_frame_epoch: u64,
}

impl State {
    fn frame_mark(&self, dev: usize) -> Option<FrameMark> {
        let epoch = self.present_epochs.get(&dev).copied().unwrap_or(0);
        (self.rates.contains_key(&dev) && epoch != u64::MAX).then_some(FrameMark {
            present_epoch: epoch, last_submit: self.next_submit,
        })
    }

    fn same_frame_window(&self, dev: usize, mark: Option<FrameMark>) -> bool {
        mark.zip(self.frame_mark(dev)).is_some_and(|(before, now)| before.present_epoch == now.present_epoch)
    }

    fn close_present_window(&mut self, dev: usize) {
        // Allocate process-unique epochs. A recycled device/WSI handle cannot
        // turn a delayed callback's old mark into a new valid window.
        self.next_frame_epoch = self.next_frame_epoch.saturating_add(1);
        self.present_epochs.insert(dev, self.next_frame_epoch);
    }

    fn install_chain(&mut self, dev: usize, swapchain: VkSwapchainKHR, new: Chain) {
        // WSI handles may be reused. Retire all old targets/proofs, not just the map entry.
        self.retire(dev, swapchain);
        self.close_present_window(dev);
        self.chains.insert((dev, swapchain), new);
    }

    fn observe_pipeline(&mut self, dev: usize, original: VkPipeline, format: i32) {
        if self.observed.contains_key(&(dev, original)) || self.observed.len() < MAX_PIPELINE_OBSERVATIONS {
            self.observed.insert((dev, original), (format, None));
        } else {
            self.observation_overflow.insert(dev);
        }
    }

    fn readback(&self, chain: u64, permit: Option<HalfRatePermit>) -> Reason {
        let Some((&(dev, _), c)) = self.chains.iter().find(|(_, c)| c.generation == chain)
            else { return Reason::TargetUnknown; };
        if self.feature_disabled.contains(&dev) { return Reason::FeatureNotEnabled; }
        if self.application_vrs.contains(&dev) { return Reason::ApplicationOwned; }
        let Some(rates) = self.rates.get(&dev) else { return Reason::Unknown; };
        if rates.choose(SAMPLE_1).is_none() { return Reason::RateUnavailable; }
        if !c.targets_known { return Reason::TargetUnknown; }
        if let Some(p) = permit.filter(|p| p.chain_generation == chain && self.live(*p)) {
            // Irreversible-recording debt survives a reset or a one-shot submit;
            // it must not impersonate a currently recordable/presentable sample.
            if self.commands.iter().any(|(&(d, _), c)| d == dev && !c.mixed
                && (c.recording || c.ready) && c.covered.is_some_and(|x| x.proof.permit == p))
                || self.signals.values().any(|x| x.coverage.proof.permit == p)
            {
                return Reason::WaitingForSubmit;
            }
            if self.variants.iter().any(|(&(d, _), v)| d == dev && v.format == c.format && v.permit == p) {
                return Reason::WaitingForDraw;
            }
            if self.observed.iter().any(|(&(d, _), (format, failed))|
                d == dev && *format == c.format && *failed == Some(p)) {
                return Reason::VariantFailed;
            }
        } else if permit.is_some() { return Reason::Unknown; }
        if self.observed.iter().any(|(&(d, _), (format, _))| d == dev && *format == c.format) {
            return Reason::PrebuiltWithoutGrant;
        }
        if self.observation_overflow.contains(&dev) { Reason::Unknown } else { Reason::NoObservedOpportunity }
    }

    fn live(&self, permit: HalfRatePermit) -> bool {
        self.permits.get(&permit.chain_generation) == Some(&permit)
    }

    fn sample_current(&self, permit: HalfRatePermit, sequence: u64) -> bool {
        self.live(permit) && self.current_samples.get(&permit.chain_generation) == Some(&sequence)
    }

    fn forget_frame_sample(&mut self, chain: u64) {
        self.current_samples.remove(&chain);
        self.evidence.retain(|e| e.permit.chain_generation != chain);
    }

    fn withdraw(&mut self, chain: u64) {
        self.forget_frame_sample(chain);
        self.signals.retain(|_, s| s.coverage.proof.target.chain != chain);
        for (_, failed) in self.observed.values_mut() {
            if failed.is_some_and(|p| p.chain_generation == chain) { *failed = None; }
        }
        if let Some(permit) = self.permits.remove(&chain)
            && self.started_recording.remove(&chain)
        {
            self.retired_permits.insert(chain);
            self.retired_launches.insert(permit.launch_generation);
        }
    }

    fn retire(&mut self, dev: usize, swapchain: VkSwapchainKHR) {
        let Some(chain) = self.chains.remove(&(dev, swapchain)) else {
            return;
        };
        let id = chain.generation;
        self.close_present_window(dev);
        self.withdraw(id);
        self.retired_permits.remove(&id); // This WSI generation can never return.
        self.images.retain(|_, image| image.chain != id);
        self.views.retain(|_, target| target.chain != id);
    }

    fn reserve_recording(&mut self, permit: HalfRatePermit, connection: u64) -> bool {
        if permit.connection_generation != connection || !self.live(permit) {
            return false;
        }
        self.started_recording.insert(permit.chain_generation);
        true
    }

    fn disable_device(&mut self, dev: usize) {
        self.rates.remove(&dev);
        self.feature_disabled.remove(&dev);
        self.observation_overflow.remove(&dev);
        self.observed.retain(|&(d, _), _| d != dev);
        self.application_vrs.remove(&dev);
        let sw: Vec<_> = self
            .chains
            .keys()
            .filter_map(|&(d, sw)| (d == dev).then_some(sw))
            .collect();
        for chain in sw {
            self.retire(dev, chain);
        }
        self.shaders.retain(|&(d, _)| d != dev);
        self.commands.retain(|&(d, _), _| d != dev);
        self.binaries.retain(|&(d, _)| d != dev);
        self.signals.retain(|&(d, _), _| d != dev);
        self.present_epochs.remove(&dev);
        // Retain private pipeline handles until legal destruction.
    }

    fn revoke(&mut self, connection: u64) {
        let ids: Vec<_> = self
            .permits
            .iter()
            .filter_map(|(&id, p)| (p.connection_generation == connection).then_some(id))
            .collect();
        for id in ids {
            if let Some((&(dev, _), _)) = self.chains.iter().find(|(_, chain)| chain.generation == id) {
                self.close_present_window(dev);
            }
            self.withdraw(id);
        }
        self.signals
            .retain(|_, s| s.coverage.proof.permit.connection_generation != connection);
        self.evidence
            .retain(|e| e.permit.connection_generation != connection);
    }

    fn admit(&mut self, permit: HalfRatePermit) -> HalfRateAdmission {
        if [
            permit.connection_generation,
            permit.launch_generation,
            permit.output_generation,
            permit.request_id,
            permit.chain_generation,
        ]
        .contains(&0)
        {
            return HalfRateAdmission::StaleOrUnknownChain;
        }
        if self.retired_permits.contains(&permit.chain_generation)
            || self.retired_launches.contains(&permit.launch_generation)
        {
            return HalfRateAdmission::NextLaunchRequired;
        }
        let Some((&(dev, _), chain)) = self
            .chains
            .iter()
            .find(|(_, chain)| chain.generation == permit.chain_generation)
        else {
            return HalfRateAdmission::StaleOrUnknownChain;
        };
        if !chain.targets_known || self.application_vrs.contains(&dev)
            || self
                .rates
                .get(&dev)
                .and_then(|r| r.choose(SAMPLE_1))
                .is_none()
        {
            return HalfRateAdmission::Unsupported;
        }
        match self.permits.get(&permit.chain_generation) {
            Some(current) if *current != permit => HalfRateAdmission::NextLaunchRequired,
            Some(_) => HalfRateAdmission::Armed,
            None => {
                // Reuse an undrawn private variant only within its original device,
                // connection, launch, output and WSI generation, after a newer grant.
                for (&(d, _), variant) in &mut self.variants {
                    let old = variant.permit;
                    if d == dev && old.request_id < permit.request_id
                        && (HalfRatePermit { request_id: permit.request_id, ..old }) == permit
                    {
                        variant.permit = permit;
                    }
                }
                self.permits.insert(permit.chain_generation, permit);
                HalfRateAdmission::Armed
            }
        }
    }

    fn observe_submit(
        &mut self,
        dev: usize,
        queue: usize,
        waits: &[VkSemaphore],
        commands: &[VkCommandBuffer],
        signals: &[VkSemaphore],
        eligible: bool,
    ) {
        for &sem in waits.iter().chain(signals) {
            self.take_submit_edge(dev, sem);
        }
        // Injection is restricted to ONE_TIME_SUBMIT recordings. Consume every
        // submitted recording even if another buffer or submit metadata prevents
        // correlation. A handle reuse needs a fresh begin/end and a new draw.
        let mut valid = eligible && queue != 0;
        let mut covered: Option<Coverage> = None;
        for &cb in commands {
            let Some(rec) = self.commands.get_mut(&(dev, cb as usize)) else {
                valid = false;
                continue;
            };
            let was_ready = std::mem::take(&mut rec.ready);
            let observed = rec.covered.take();
            valid &= was_ready && !rec.mixed;
            let Some(observed) = observed else { continue };
            valid &= self.live(observed.proof.permit);
            match covered.as_mut() {
                Some(c) if c.proof == observed.proof => {
                    c.count = c.count.saturating_add(observed.count);
                }
                Some(_) => valid = false,
                None => covered = Some(observed),
            }
        }
        if !valid { return; }
        if let Some(coverage) = covered {
            let Some(sequence) = self.next_submit.checked_add(1) else { return };
            self.next_submit = sequence;
            for &sem in signals {
                if self.binaries.contains(&(dev, sem)) {
                    self.signals.insert(
                        (dev, sem),
                        Submission {
                            queue,
                            sequence: self.next_submit,
                            coverage,
                        },
                    );
                }
            }
        }
    }

    // One submit can signal several binary semaphores. A failed, ambiguous or
    // wrong-image present consumes its proof too; an alias must not resurrect it.
    fn take_submit_edge(&mut self, dev: usize, sem: VkSemaphore) -> Option<Submission> {
        let edge = self.signals.remove(&(dev, sem))?;
        self.signals.retain(|&(d, _), other| d != dev || other.sequence != edge.sequence);
        Some(edge)
    }

    fn observe_present(
        &mut self,
        dev: usize,
        queue: usize,
        waits: &[VkSemaphore],
        swapchain: VkSwapchainKHR,
        image_index: u32,
        accepted: bool,
        connection_generation: u64,
        mark: Option<FrameMark>,
    ) {
        let ordered = self.same_frame_window(dev, mark);
        self.close_present_window(dev);
        let chain = self.chains.get(&(dev, swapchain)).map(|c| c.generation);
        let mut chosen = None::<Submission>;
        let mut mixed = false;
        for &sem in waits {
            let Some(s) = self.take_submit_edge(dev, sem) else {
                continue;
            };
            // A local binary wait is the GPU dependency, including between
            // queues on the same logical device. Queue identity alone is not.
            if queue == 0 || s.queue == 0 || mark.is_none_or(|m| s.sequence > m.last_submit)
                || Some(s.coverage.proof.target.chain) != chain
                || s.coverage.proof.target.image_index != image_index
            {
                mixed = true;
                continue;
            }
            if chosen.is_some_and(|p| p.sequence != s.sequence) {
                mixed = true;
            }
            chosen = Some(s);
        }
        if let Some(id) = chain {
            // An untouched signal for this same image belongs to the previous
            // frame; it must not authenticate a later presentation of the image.
            self.signals.retain(|&(d, _), s| d != dev || s.coverage.proof.target.chain != id
                || s.coverage.proof.target.image_index != image_index);
            // Readback is about the latest presentation, not an undrained old receipt.
            self.forget_frame_sample(id);
        }
        let Some(s) = chosen.filter(|_| accepted && ordered && !mixed) else {
            return;
        };
        let coverage = s.coverage;
        if !self.live(coverage.proof.permit)
            || coverage.proof.permit.connection_generation != connection_generation
        {
            return;
        }
        if self.evidence.len() == 128 {
            self.evidence.pop_front();
        }
        self.current_samples.insert(coverage.proof.permit.chain_generation, s.sequence);
        self.evidence.push_back(HalfRateEvidence {
            permit: coverage.proof.permit,
            submit_sequence: s.sequence,
            image_index,
            fragment_width: coverage.proof.rate.0,
            fragment_height: coverage.proof.rate.1,
            covered_draws: coverage.count,
        });
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call only after authenticating the current, specifically managed, native
/// game (not Aurora/the FG helper) and matching the launch/output generations.
pub(crate) fn install_permit(permit: HalfRatePermit) -> HalfRateAdmission {
    if permit.connection_generation != crate::net::shared().connection_generation() {
        return HalfRateAdmission::StaleOrUnknownChain;
    }
    state().admit(permit)
}

pub(crate) fn permit_live(permit: HalfRatePermit) -> bool {
    state().live(permit)
}

pub(crate) fn sample_current(permit: HalfRatePermit, sequence: u64) -> bool {
    state().sample_current(permit, sequence)
}

pub(crate) fn restart_required(launch: u64) -> bool {
    state().retired_launches.contains(&launch)
}

pub(crate) fn revoke_permit(connection_generation: u64) {
    state().revoke(connection_generation);
}

pub(crate) fn capabilities() -> Vec<HalfRateCapability> {
    let s = state();
    s.chains
        .iter()
        .map(|(&(dev, _), c)| {
            let rates = s.rates.get(&dev).copied().unwrap_or_default();
            HalfRateCapability {
                chain_generation: c.generation,
                reported_2x1_sample_mask: rates.horizontal,
                reported_1x2_sample_mask: rates.vertical,
                supported: c.targets_known && !s.application_vrs.contains(&dev) && rates.choose(SAMPLE_1).is_some(),
            }
        })
        .collect()
}

pub(crate) fn readback(chain: u64, permit: Option<HalfRatePermit>) -> Reason {
    state().readback(chain, permit)
}

pub(crate) fn drain_evidence(connection_generation: u64) -> Vec<HalfRateEvidence> {
    if connection_generation == 0
        || connection_generation != crate::net::shared().connection_generation()
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    state().evidence.retain(|e| {
        if e.permit.connection_generation == connection_generation {
            out.push(*e);
            false
        } else {
            true
        }
    });
    out
}

pub(super) fn frame_mark(dev: usize) -> Option<FrameMark> {
    state().frame_mark(dev)
}

pub(super) fn instance_created(key: usize, instance: VkInstance) {
    state().instances.insert(key, instance as usize);
}
pub(super) fn instance_destroyed(key: usize) {
    let mut s = state();
    s.instances.remove(&key);
    let surfaces: Vec<_> = s
        .chains
        .iter()
        .filter_map(|(&(d, w), c)| (c.surface.0 == key).then_some((d, w)))
        .collect();
    for (dev, swapchain) in surfaces {
        s.retire(dev, swapchain);
    }
}
pub(super) fn surface_destroyed(surface: (usize, VkSurfaceKHR)) {
    let mut s = state();
    let targets: Vec<_> = s
        .chains
        .iter()
        .filter_map(|(&(d, w), c)| (c.surface == surface).then_some((d, w)))
        .collect();
    for (dev, swapchain) in targets {
        s.retire(dev, swapchain);
    }
}
pub(super) fn chain_retired(dev: usize, swapchain: VkSwapchainKHR) {
    state().retire(dev, swapchain);
}

unsafe fn items<'a, T>(count: u32, p: *const T) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    if p.is_null() || count as usize > isize::MAX as usize / std::mem::size_of::<T>() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(p, count as usize) })
}

unsafe fn pipeline_rate_enabled(ci: *const VkDeviceCreateInfo) -> bool {
    let Some(ci) = (unsafe { ci.as_ref() }) else {
        return false;
    };
    let Some(extensions) = (unsafe { items(ci.enabledExtensionCount, ci.ppEnabledExtensionNames) })
    else {
        return false;
    };
    if !extensions
        .iter()
        .any(|&p| !p.is_null() && unsafe { CStr::from_ptr(p) == c"VK_KHR_fragment_shading_rate" })
    {
        return false;
    }
    let mut n = ci.pNext.cast::<VkBaseInStructure>();
    for _ in 0..128 {
        let Some(header) = (unsafe { n.as_ref() }) else {
            return false;
        };
        if header.sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR {
            let f = unsafe { &*n.cast::<VkPhysicalDeviceFragmentShadingRateFeaturesKHR>() };
            return f.pipelineFragmentShadingRate != 0;
        }
        n = header.pNext.cast();
    }
    false
}

fn query_rates(
    mut driver: impl FnMut(*mut u32, *mut VkPhysicalDeviceFragmentShadingRateKHR) -> VkResult,
) -> Option<Rates> {
    for _ in 0..4 {
        let mut count = 0;
        if driver(&mut count, ptr::null_mut()) != VK_SUCCESS || count > MAX_QUERY_COUNT {
            return None;
        }
        if count == 0 {
            return Some(Rates::default());
        }
        let mut list: Vec<_> = (0..count)
            .map(|_| VkPhysicalDeviceFragmentShadingRateKHR {
                sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_KHR,
                pNext: ptr::null_mut(),
                sampleCounts: 0,
                fragmentSize: VkExtent2D {
                    width: 0,
                    height: 0,
                },
            })
            .collect();
        let result = driver(&mut count, list.as_mut_ptr());
        if result == VK_VRS_INCOMPLETE {
            continue;
        }
        if result != VK_SUCCESS || count as usize > list.len() {
            return None;
        }
        let mut rates = Rates::default();
        for r in &list[..count as usize] {
            match (r.fragmentSize.width, r.fragmentSize.height) {
                (2, 1) => rates.horizontal |= r.sampleCounts,
                (1, 2) => rates.vertical |= r.sampleCounts,
                _ => {}
            }
        }
        return Some(rates);
    }
    None
}

pub(super) unsafe fn device_created(
    dev: usize,
    inst: usize,
    physical: VkPhysicalDevice,
    info: *const VkDeviceCreateInfo,
    gipa: PFN_vkGetInstanceProcAddr,
) {
    if !crate::net::is_enabled() { return; }
    if !unsafe { pipeline_rate_enabled(info) } {
        state().feature_disabled.insert(dev);
        return;
    }
    let instance = state().instances.get(&inst).copied();
    let Some(instance) = instance else { return };
    let Some(f) = (unsafe {
        gipa(
            instance as VkInstance,
            c"vkGetPhysicalDeviceFragmentShadingRatesKHR".as_ptr(),
        )
    }) else {
        return;
    };
    let f: PFN_vkGetPhysicalDeviceFragmentShadingRatesKHR = unsafe { std::mem::transmute(f) };
    if let Some(rates) = query_rates(|n, p| unsafe { f(physical, n, p) }) {
        state().rates.insert(dev, rates);
    }
}

pub(super) unsafe fn device_destroyed(dev: usize, device: VkDevice, gdpa: PFN_vkGetDeviceProcAddr) {
    let variants: Vec<_> = {
        let mut s = state();
        s.disable_device(dev);
        let private: Vec<_> = s
            .variants
            .iter()
            .filter_map(|(&(d, _), v)| (d == dev).then_some(v.pipeline))
            .collect();
        s.variants.retain(|&(d, _), _| d != dev);
        private
    };
    if !variants.is_empty() {
        if let Some(f) = unsafe { gdpa(device, c"vkDestroyPipeline".as_ptr()) } {
            let f: PFN_vkDestroyPipeline = unsafe { std::mem::transmute(f) };
            for pipeline in variants {
                unsafe { f(device, pipeline, ptr::null()) };
            }
        }
    }
}

pub(super) fn device_result(dev: usize, result: VkResult) {
    if result == VK_VRS_DEVICE_LOST {
        state().disable_device(dev);
    }
}

pub(super) fn forget_signals(dev: usize, result: VkResult) {
    if result == VK_SUCCESS {
        state().signals.retain(|&(d, _), _| d != dev);
    }
    device_result(dev, result);
}

// A reported hardware rate does not prove a usable target on this WSI
// generation. Unknown or ambiguous image indices cannot produce a grant.
fn known_image_indices(images: &[VkImage]) -> bool {
    !images.is_empty() && images.iter().enumerate()
        .all(|(index, image)| *image != 0 && !images[..index].contains(image))
}

pub(super) unsafe fn chain_created(
    device: VkDevice,
    dev: usize,
    swapchain: VkSwapchainKHR,
    generation: u64,
    surface: (usize, VkSurfaceKHR),
    format: i32,
) {
    {
        let mut s = state();
        s.install_chain(
            dev, swapchain,
            Chain {
                generation,
                surface,
                format,
                targets_known: false,
            },
        );
        if s.rates.get(&dev).and_then(|r| r.choose(SAMPLE_1)).is_none() {
            return;
        }
    }
    let Some((_, get)) =
        (unsafe { next::<PFN_vkGetSwapchainImagesKHR>(device, c"vkGetSwapchainImagesKHR") })
    else {
        return;
    };
    for _ in 0..4 {
        let mut count = 0;
        let r = unsafe { get(device, swapchain, &mut count, ptr::null_mut()) };
        if r != VK_SUCCESS || count == 0 || count > MAX_QUERY_COUNT {
            device_result(dev, r);
            return;
        }
        let mut images = vec![0; count as usize];
        let r = unsafe { get(device, swapchain, &mut count, images.as_mut_ptr()) };
        if r == VK_VRS_INCOMPLETE {
            continue;
        }
        if r != VK_SUCCESS || count == 0 || count as usize > images.len() {
            device_result(dev, r);
            return;
        }
        let mut s = state();
        if !s.rates.contains_key(&dev)
            || !s
                .chains
                .get(&(dev, swapchain))
                .is_some_and(|c| c.generation == generation)
        {
            return;
        }
        let observed = &images[..count as usize];
        if !known_image_indices(observed) {
            return;
        }
        for (index, &image) in observed.iter().enumerate() {
            s.images.insert((dev, image), Target {
                chain: generation, image_index: index as u32, format,
            });
        }
        if let Some(chain) = s.chains.get_mut(&(dev, swapchain)) {
            chain.targets_known = true;
        }
        return;
    }
}

fn simple_shader(words: &[u32]) -> bool {
    if words.len() < 5 || words[0] != 0x0723_0203 {
        return false;
    }
    let mut tail = &words[5..];
    let mut declared_shader = false;
    while let Some(&head) = tail.first() {
        let len = (head >> 16) as usize;
        if len == 0 || len > tail.len() {
            return false;
        }
        let ins = &tail[..len];
        match (head as u16, ins) {
            // Only Matrix and Shader capabilities. Disallow extensions, shader
            // objects/modules with implicit features, sample interlock etc.
            (17, [_, 0]) => {}
            (17, [_, 1]) => declared_shader = true,
            (10 | 17, _) => return false,
            (71, [_, _, 11, b, ..]) | (72, [_, _, _, 11, b, ..])
                if matches!(*b, 18 | 19 | 20 | 22 | 4432 | 4444 | 5014) =>
            {
                // SampleId, SamplePosition, SampleMask, FragDepth, shading-rate
                // builtins, FragStencilRefEXT.
                return false;
            }
            _ => {}
        }
        tail = &tail[len..];
    }
    declared_shader
}

unsafe extern "C" fn create_shader(
    device: VkDevice,
    ci: *const VkShaderModuleCreateInfo,
    alloc: *const c_void,
    result: *mut VkShaderModule,
) -> VkResult {
    let Some((dev, f)) =
        (unsafe { next::<PFN_vkCreateShaderModule>(device, c"vkCreateShaderModule") })
    else {
        return -3;
    };
    let r = unsafe { f(device, ci, alloc, result) };
    device_result(dev, r);
    if r != VK_SUCCESS || result.is_null() || !state().rates.contains_key(&dev) {
        return r;
    }
    let valid = unsafe { ci.as_ref() }.is_some_and(|ci| {
        ci.pNext.is_null()
            && ci.flags == 0
            && ci.codeSize % 4 == 0
            && ci.codeSize / 4 <= 1_048_576
            && unsafe { items((ci.codeSize / 4) as u32, ci.pCode) }.is_some_and(simple_shader)
    });
    if valid {
        state().shaders.insert((dev, unsafe { *result }));
    }
    r
}

unsafe extern "C" fn destroy_shader(
    device: VkDevice,
    shader: VkShaderModule,
    alloc: *const c_void,
) {
    if let Some((dev, f)) =
        unsafe { next::<PFN_vkDestroyShaderModule>(device, c"vkDestroyShaderModule") }
    {
        state().shaders.remove(&(dev, shader));
        unsafe { f(device, shader, alloc) };
    }
}

fn app_vrs(dev: usize) {
    let mut s = state();
    if !s.rates.contains_key(&dev) || !s.application_vrs.insert(dev) {
        return;
    }
    let revoked: Vec<_> = s
        .chains
        .iter()
        .filter_map(|(&(d, _), chain)| {
            (d == dev)
                .then(|| s.permits.get(&chain.generation).copied())
                .flatten()
        })
        .collect();
    for permit in revoked {
        s.revoke(permit.connection_generation);
    }
}

unsafe fn pipeline_owns_rate(ci: &VkGraphicsPipelineCreateInfo) -> bool {
    let mut p = ci.pNext.cast::<VkBaseInStructure>();
    let mut ordinary = ci.flags == 0;
    for _ in 0..64 {
        let Some(h) = (unsafe { p.as_ref() }) else {
            // Pipeline libraries and unknown extensions may ignore otherwise
            // required create-info members; never inspect them in that case.
            return ordinary
                && unsafe { ci.pDynamicState.as_ref() }.is_some_and(|d| {
                    unsafe { items(d.dynamicStateCount, d.pDynamicStates) }.is_some_and(|states| {
                        states.contains(&VK_DYNAMIC_STATE_FRAGMENT_SHADING_RATE_KHR)
                    })
                });
        };
        if h.sType == VK_STRUCTURE_TYPE_PIPELINE_FRAGMENT_SHADING_RATE_STATE_CREATE_INFO_KHR {
            return true;
        }
        ordinary &= h.sType == VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO;
        p = h.pNext;
    }
    false
}

unsafe fn compatible_format(
    s: &State,
    dev: usize,
    ci: &VkGraphicsPipelineCreateInfo,
) -> Option<i32> {
    if s.application_vrs.contains(&dev) || ci.flags != 0 || ci.renderPass != 0 || ci.subpass != 0 {
        return None;
    }
    // Exactly the known dynamic-rendering link. Static shading rate, density
    // maps, library links and unknown create extensions receive no variant.
    let head = unsafe { ci.pNext.cast::<VkBaseInStructure>().as_ref() }?;
    if head.sType != VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO || !head.pNext.is_null() {
        return None;
    }
    let rendering = unsafe { &*ci.pNext.cast::<VkPipelineRenderingCreateInfo>() };
    if rendering.viewMask != 0
        || rendering.colorAttachmentCount != 1
        || rendering.depthAttachmentFormat != 0
        || rendering.stencilAttachmentFormat != 0
        || rendering.pColorAttachmentFormats.is_null()
    {
        return None;
    }
    let format = unsafe { *rendering.pColorAttachmentFormats };
    if format == 0 {
        return None;
    }
    let samples = unsafe { ci.pMultisampleState.as_ref() }?;
    if !samples.pNext.is_null()
        || samples.flags != 0
        || samples.rasterizationSamples != SAMPLE_1
        || samples.sampleShadingEnable != 0
        || !samples.pSampleMask.is_null()
        || samples.alphaToCoverageEnable != 0
        || samples.alphaToOneEnable != 0
    {
        return None;
    }
    if let Some(d) = unsafe { ci.pDynamicState.as_ref() } {
        if !d.pNext.is_null() || d.flags != 0 {
            return None;
        }
        let states = unsafe { items(d.dynamicStateCount, d.pDynamicStates) }?;
        // Known viewport/scissor are identical in the app and the variant.
        // Dynamic shading rate/specimen counts and all unknown states are disallowed.
        if states.iter().any(|&value| !matches!(value, 0 | 1)) {
            return None;
        }
    }
    let stages = unsafe { items(ci.stageCount, ci.pStages) }?;
    if stages.len() != 2
        || !stages.iter().any(|stage| stage.stage == 1)
        || !stages.iter().any(|stage| stage.stage == 16)
        || stages.iter().any(|stage| {
            !stage.pNext.is_null() || stage.flags != 0 || !s.shaders.contains(&(dev, stage.module))
        })
    {
        return None;
    }
    let raster = unsafe { ci.pRasterizationState.as_ref() }?;
    let blend = unsafe { ci.pColorBlendState.as_ref() }?;
    if !raster.pNext.is_null()
        || raster.rasterizerDiscardEnable != 0
        || !blend.pNext.is_null()
        || blend.attachmentCount != 1
        || unsafe { ci.pVertexInputState.as_ref() }.is_some_and(|x| !x.pNext.is_null())
        || unsafe { ci.pInputAssemblyState.as_ref() }.is_some_and(|x| !x.pNext.is_null())
        || unsafe { ci.pViewportState.as_ref() }.is_some_and(|x| !x.pNext.is_null())
    {
        return None;
    }
    Some(format)
}

fn creation_permit(s: &State, dev: usize, format: i32) -> Option<HalfRatePermit> {
    let mut matches = s.chains.iter().filter_map(|(&(d, _), c)| {
        (d == dev && c.format == format).then(|| s.permits.get(&c.generation).copied()).flatten()
    });
    let permit = matches.next()?;
    (matches.next().is_none() && permit.connection_generation == crate::net::shared().connection_generation())
        .then_some(permit)
}

unsafe extern "C" fn create_graphics(
    device: VkDevice,
    cache: u64,
    count: u32,
    info: *const VkGraphicsPipelineCreateInfo,
    alloc: *const c_void,
    out: *mut VkPipeline,
) -> VkResult {
    let Some((dev, create)) =
        (unsafe { next::<PFN_vkCreateGraphicsPipelines>(device, c"vkCreateGraphicsPipelines") })
    else {
        return -3;
    };
    let result = unsafe { create(device, cache, count, info, alloc, out) };
    device_result(dev, result);
    if result != VK_SUCCESS || out.is_null() {
        return result;
    }
    let Some(rate) = state().rates.get(&dev).and_then(|r| r.choose(SAMPLE_1)) else {
        return result;
    };
    let Some(infos) = (unsafe { items(count, info) }) else {
        return result;
    };
    if infos.iter().any(|ci| unsafe { pipeline_owns_rate(ci) }) {
        app_vrs(dev);
        return result;
    }
    if !alloc.is_null() {
        return result;
    }
    let destroy = unsafe { next::<PFN_vkDestroyPipeline>(device, c"vkDestroyPipeline") }.map(|(_, f)| f);
    for (i, ci) in infos.iter().enumerate() {
        let original = unsafe { *out.add(i) };
        if original == 0 {
            continue;
        }
        let (format, permit) = {
            let mut s = state();
            let Some(format) = (unsafe { compatible_format(&s, dev, ci) }) else { continue; };
            s.observe_pipeline(dev, original, format);
            (format, creation_permit(&s, dev, format))
        };
        let (Some(permit), Some(destroy)) = (permit, destroy) else { continue; };
        // Observation alone never calls the driver. Re-check the existing
        // scoped grant without holding a registry lock across Vulkan calls.
        if !crate::net::shared().current_half_recording(permit) || !state().live(permit) { continue; }
        let fragment = VkPipelineFragmentShadingRateStateCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_PIPELINE_FRAGMENT_SHADING_RATE_STATE_CREATE_INFO_KHR,
            pNext: ci.pNext,
            fragmentSize: VkExtent2D {
                width: rate.0,
                height: rate.1,
            },
            combinerOps: [VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR; 2],
        };
        // C ABI create info consists only of scalars and borrowed pointers.
        let mut local = unsafe { ptr::read(ci) };
        local.pNext = (&fragment as *const VkPipelineFragmentShadingRateStateCreateInfoKHR).cast();
        let mut private = 0;
        let r = unsafe { create(device, 0, 1, &local, ptr::null(), &mut private) };
        if r == VK_SUCCESS && private != 0 && crate::net::shared().current_half_recording(permit) {
            let mut s = state();
            if !s.live(permit) { drop(s); unsafe { destroy(device, private, ptr::null()) }; continue; }
            s.variants.insert(
                (dev, original),
                Variant {
                    pipeline: private,
                    rate,
                    format,
                    permit,
                },
            );
        } else {
            if r != VK_SUCCESS || private == 0 {
                let mut s = state();
                if s.live(permit) && let Some(observation) = s.observed.get_mut(&(dev, original)) {
                    observation.1 = Some(permit);
                }
            }
            if private != 0 {
                unsafe { destroy(device, private, ptr::null()) };
            }
            device_result(dev, r);
            if r == VK_VRS_DEVICE_LOST {
                break;
            }
        }
    }
    result
}

unsafe extern "C" fn destroy_graphics(
    device: VkDevice,
    pipeline: VkPipeline,
    alloc: *const c_void,
) {
    if let Some((dev, f)) = unsafe { next::<PFN_vkDestroyPipeline>(device, c"vkDestroyPipeline") } {
        let private = {
            let mut s = state();
            s.observed.remove(&(dev, pipeline));
            s.variants.remove(&(dev, pipeline))
        };
        if let Some(v) = private {
            unsafe { f(device, v.pipeline, ptr::null()) };
        }
        unsafe { f(device, pipeline, alloc) };
    }
}

unsafe extern "C" fn create_view(
    device: VkDevice,
    info: *const VkImageViewCreateInfo,
    alloc: *const c_void,
    result: *mut VkImageView,
) -> VkResult {
    let Some((dev, f)) = (unsafe { next::<PFN_vkCreateImageView>(device, c"vkCreateImageView") })
    else {
        return -3;
    };
    let r = unsafe { f(device, info, alloc, result) };
    device_result(dev, r);
    if r == VK_SUCCESS && !result.is_null() {
        if let Some(ci) = unsafe { info.as_ref() } {
            let mut s = state();
            if ci.pNext.is_null()
                && ci.flags == 0
                && ci.viewType == 1
                && ci.subresourceRange.aspectMask == 1
                && ci.subresourceRange.baseMipLevel == 0
                && ci.subresourceRange.baseArrayLayer == 0
                && ci.subresourceRange.levelCount == 1
                && ci.subresourceRange.layerCount == 1
                && let Some(target) = s.images.get(&(dev, ci.image)).copied()
                && ci.format == target.format
            {
                s.views.insert((dev, unsafe { *result }), target);
            }
        }
    }
    r
}

unsafe extern "C" fn destroy_view(device: VkDevice, view: VkImageView, alloc: *const c_void) {
    if let Some((dev, f)) = unsafe { next::<PFN_vkDestroyImageView>(device, c"vkDestroyImageView") }
    {
        state().views.remove(&(dev, view));
        unsafe { f(device, view, alloc) };
    }
}

unsafe extern "C" fn allocate(
    device: VkDevice,
    info: *const VkCommandBufferAllocateInfo,
    out: *mut VkCommandBuffer,
) -> VkResult {
    let Some((dev, f)) =
        (unsafe { next::<PFN_vkAllocateCommandBuffers>(device, c"vkAllocateCommandBuffers") })
    else {
        return -3;
    };
    let r = unsafe { f(device, info, out) };
    device_result(dev, r);
    if r == VK_SUCCESS
        && let Some(ci) = unsafe { info.as_ref() }
        && ci.pNext.is_null()
        && ci.level == 0
        && let Some(buffers) = unsafe { items(ci.commandBufferCount, out) }
    {
        let mut s = state();
        if s.rates.contains_key(&dev) {
            for &cb in buffers {
                s.commands.insert(
                    (dev, cb as usize),
                    Command {
                        pool: ci.commandPool,
                        ..Command::default()
                    },
                );
            }
        }
    }
    r
}

unsafe extern "C" fn free(
    device: VkDevice,
    pool: VkCommandPool,
    count: u32,
    buffers: *const VkCommandBuffer,
) {
    type Free = unsafe extern "C" fn(VkDevice, VkCommandPool, u32, *const VkCommandBuffer);
    if let Some((dev, f)) = unsafe { next::<Free>(device, c"vkFreeCommandBuffers") } {
        if let Some(buffers) = unsafe { items(count, buffers) } {
            let mut s = state();
            for &cb in buffers {
                s.commands.remove(&(dev, cb as usize));
            }
        }
        unsafe { f(device, pool, count, buffers) };
    }
}

unsafe extern "C" fn destroy_pool(device: VkDevice, pool: VkCommandPool, alloc: *const c_void) {
    if let Some((dev, f)) =
        unsafe { next::<PFN_vkDestroyCommandPool>(device, c"vkDestroyCommandPool") }
    {
        state()
            .commands
            .retain(|&(d, _), c| d != dev || c.pool != pool);
        unsafe { f(device, pool, alloc) };
    }
}

unsafe extern "C" fn reset_pool(device: VkDevice, pool: VkCommandPool, flags: VkFlags) -> VkResult {
    type Reset = unsafe extern "C" fn(VkDevice, VkCommandPool, VkFlags) -> VkResult;
    let Some((dev, f)) = (unsafe { next::<Reset>(device, c"vkResetCommandPool") }) else {
        return -3;
    };
    let r = unsafe { f(device, pool, flags) };
    device_result(dev, r);
    if r == VK_SUCCESS {
        for (&(d, _), c) in &mut state().commands {
            if d == dev && c.pool == pool {
                c.reset();
            }
        }
    }
    r
}

unsafe extern "C" fn begin_command(
    cb: VkCommandBuffer,
    info: *const VkCommandBufferBeginInfo,
) -> VkResult {
    let Some((dev, f)) = (unsafe { next::<PFN_vkBeginCommandBuffer>(cb, c"vkBeginCommandBuffer") })
    else {
        return -3;
    };
    let r = unsafe { f(cb, info) };
    device_result(dev, r);
    if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
        c.reset();
        // Limit injected commands to recordings promised to be submitted
        // only once. No secondary, inherited or simultaneous-use buffers.
        c.recording = r == VK_SUCCESS
            && unsafe { info.as_ref() }.is_some_and(|i| i.pNext.is_null() && i.flags == 1);
    }
    r
}

unsafe extern "C" fn end_command(cb: VkCommandBuffer) -> VkResult {
    let Some((dev, f)) = (unsafe { next::<PFN_vkEndCommandBuffer>(cb, c"vkEndCommandBuffer") })
    else {
        return -3;
    };
    let r = unsafe { f(cb) };
    device_result(dev, r);
    if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
        c.ready = c.recording && r == VK_SUCCESS && c.target.is_none();
        c.recording = false;
    }
    r
}

unsafe extern "C" fn reset_command(cb: VkCommandBuffer, flags: VkFlags) -> VkResult {
    let Some((dev, f)) = (unsafe { next::<PFN_vkResetCommandBuffer>(cb, c"vkResetCommandBuffer") })
    else {
        return -3;
    };
    let r = unsafe { f(cb, flags) };
    device_result(dev, r);
    if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
        c.reset();
    }
    r
}

unsafe fn render_target(s: &State, dev: usize, info: *const VkRenderingInfo) -> Option<Target> {
    let i = unsafe { info.as_ref() }?;
    if i.sType != VK_STRUCTURE_TYPE_RENDERING_INFO
        || !i.pNext.is_null()
        || i.flags != 0
        || i.layerCount != 1
        || i.viewMask != 0
        || i.colorAttachmentCount != 1
        || !i.pDepthAttachment.is_null()
        || !i.pStencilAttachment.is_null()
        || i.renderArea.extent.width == 0
        || i.renderArea.extent.height == 0
    {
        return None;
    }
    let c = unsafe { i.pColorAttachments.as_ref() }?;
    if c.sType != VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO
        || !c.pNext.is_null()
        || c.resolveMode != 0
        || c.resolveImageView != 0
        || c.storeOp != 0
    {
        return None;
    }
    s.views.get(&(dev, c.imageView)).copied()
}

unsafe fn enter_render(cb: VkCommandBuffer, info: *const VkRenderingInfo, name: &CStr) {
    type Begin = unsafe extern "C" fn(VkCommandBuffer, *const VkRenderingInfo);
    if let Some((dev, f)) = unsafe { next::<Begin>(cb, name) } {
        unsafe { f(cb, info) };
        let mut s = state();
        let target = unsafe { render_target(&s, dev, info) };
        if let Some(c) = s.commands.get_mut(&(dev, cb as usize)) {
            c.target = target.filter(|_| c.recording);
        }
    }
}

unsafe fn leave_render(cb: VkCommandBuffer, name: &CStr) {
    type End = unsafe extern "C" fn(VkCommandBuffer);
    if let Some((dev, f)) = unsafe { next::<End>(cb, name) } {
        if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
            c.target = None;
        }
        unsafe { f(cb) };
    }
}

unsafe extern "C" fn begin_render(cb: VkCommandBuffer, info: *const VkRenderingInfo) {
    unsafe { enter_render(cb, info, c"vkCmdBeginRendering") };
}
unsafe extern "C" fn begin_render_khr(cb: VkCommandBuffer, info: *const VkRenderingInfo) {
    unsafe { enter_render(cb, info, c"vkCmdBeginRenderingKHR") };
}
unsafe extern "C" fn end_render(cb: VkCommandBuffer) {
    unsafe { leave_render(cb, c"vkCmdEndRendering") };
}
unsafe extern "C" fn end_render_khr(cb: VkCommandBuffer) {
    unsafe { leave_render(cb, c"vkCmdEndRenderingKHR") };
}

unsafe extern "C" fn bind(cb: VkCommandBuffer, bind_point: i32, pipeline: VkPipeline) {
    if let Some((dev, f)) = unsafe { next::<PFN_vkCmdBindPipeline>(cb, c"vkCmdBindPipeline") } {
        unsafe { f(cb, bind_point, pipeline) };
        if bind_point == 0 {
            if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
                c.pipeline = pipeline;
            }
        }
    }
}

unsafe extern "C" fn set_application_rate(
    cb: VkCommandBuffer,
    size: *const VkExtent2D,
    ops: *const i32,
) {
    type Set = unsafe extern "C" fn(VkCommandBuffer, *const VkExtent2D, *const i32);
    if let Some((dev, f)) = unsafe { next::<Set>(cb, c"vkCmdSetFragmentShadingRateKHR") } {
        app_vrs(dev);
        unsafe { f(cb, size, ops) };
    }
}

unsafe extern "C" fn bind_shader_objects(
    cb: VkCommandBuffer,
    n: u32,
    stages: *const VkFlags,
    shaders: *const u64,
) {
    type Bind = unsafe extern "C" fn(VkCommandBuffer, u32, *const VkFlags, *const u64);
    if let Some((dev, f)) = unsafe { next::<Bind>(cb, c"vkCmdBindShadersEXT") } {
        if let Some(c) = state().commands.get_mut(&(dev, cb as usize)) {
            c.pipeline = 0;
        }
        unsafe { f(cb, n, stages, shaders) };
    }
}

fn choose_draw(dev: usize, cb: VkCommandBuffer) -> Option<(VkPipeline, VkPipeline, DrawProof)> {
    let s = state();
    let c = s
        .commands
        .get(&(dev, cb as usize))
        .filter(|c| c.recording)?;
    let target = c.target?;
    let permit = *s.permits.get(&target.chain)?;
    let variant = s.variants.get(&(dev, c.pipeline))?;
    if variant.format != target.format
        || variant.permit != permit
        || permit.connection_generation != crate::net::shared().connection_generation()
        || s.application_vrs.contains(&dev)
    {
        return None;
    }
    Some((
        c.pipeline,
        variant.pipeline,
        DrawProof {
            permit,
            target,
            rate: variant.rate,
        },
    ))
}

fn permit_live_for_recording(permit: HalfRatePermit) -> bool {
    // Return the boolean without retaining the registry lock across driver
    // calls (validation callbacks may reenter a different dispatch).
    let session = crate::net::shared();
    session.current_half_recording(permit)
        && state().reserve_recording(permit, session.connection_generation())
}

fn draw_with(dev: usize, cb: VkCommandBuffer, nonempty: bool, draw: impl FnOnce()) {
    if nonempty
        && let Some((original, alternate, proof)) = choose_draw(dev, cb)
        && let Some((_, bind)) = unsafe { next::<PFN_vkCmdBindPipeline>(cb, c"vkCmdBindPipeline") }
        && permit_live_for_recording(proof.permit)
    {
        // Exact same layout, render formats and dynamic-state declarations.
        // Rebind the application's own pipeline immediately, not on a later frame.
        unsafe { bind(cb, 0, alternate) };
        draw();
        unsafe { bind(cb, 0, original) };
        let mut s = state();
        if s.live(proof.permit)
            && let Some(c) = s.commands.get_mut(&(dev, cb as usize))
        {
            c.stamp(proof);
        }
    } else {
        draw();
    }
}

unsafe extern "C" fn draw(
    cb: VkCommandBuffer,
    vertices: u32,
    instances: u32,
    first: u32,
    start: u32,
) {
    type Draw = unsafe extern "C" fn(VkCommandBuffer, u32, u32, u32, u32);
    if let Some((dev, f)) = unsafe { next::<Draw>(cb, c"vkCmdDraw") } {
        draw_with(dev, cb, vertices != 0 && instances != 0, || unsafe {
            f(cb, vertices, instances, first, start)
        });
    }
}

unsafe extern "C" fn draw_indexed(
    cb: VkCommandBuffer,
    indexes: u32,
    instances: u32,
    first: u32,
    offset: i32,
    start: u32,
) {
    if let Some((dev, f)) = unsafe { next::<PFN_vkCmdDrawIndexed>(cb, c"vkCmdDrawIndexed") } {
        draw_with(dev, cb, indexes != 0 && instances != 0, || unsafe {
            f(cb, indexes, instances, first, offset, start)
        });
    }
}

// An explicit binary type is equivalent to the default. Do not infer a local
// payload from a timeline semaphore or an export/other unknown extension.
unsafe fn local_binary_create(info: *const VkSemaphoreCreateInfo) -> bool {
    let Some(ci) = (unsafe { info.as_ref() }) else { return false };
    if ci.sType != VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO || ci.flags != 0 {
        return false;
    }
    let Some(head) = (unsafe { ci.pNext.cast::<VkBaseInStructure>().as_ref() }) else {
        return true;
    };
    if head.sType != VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO || !head.pNext.is_null() {
        return false;
    }
    let typed = unsafe { &*ci.pNext.cast::<VkSemaphoreTypeCreateInfo>() };
    typed.semaphoreType == VK_SEMAPHORE_TYPE_BINARY && typed.initialValue == 0
}

unsafe extern "C" fn create_binary(
    device: VkDevice,
    info: *const VkSemaphoreCreateInfo,
    alloc: *const c_void,
    out: *mut VkSemaphore,
) -> VkResult {
    let Some((dev, f)) = (unsafe { next::<PFN_vkCreateSemaphore>(device, c"vkCreateSemaphore") })
    else {
        return -3;
    };
    let r = unsafe { f(device, info, alloc, out) };
    device_result(dev, r);
    if r == VK_SUCCESS
        && !out.is_null()
        && unsafe { local_binary_create(info) }
    {
        let mut s = state();
        if s.rates.contains_key(&dev) {
            s.binaries.insert((dev, unsafe { *out }));
        }
    }
    r
}

unsafe extern "C" fn destroy_binary(device: VkDevice, sem: VkSemaphore, alloc: *const c_void) {
    if let Some((dev, f)) = unsafe { next::<PFN_vkDestroySemaphore>(device, c"vkDestroySemaphore") }
    {
        {
            let mut s = state();
            s.binaries.remove(&(dev, sem));
            s.signals.remove(&(dev, sem));
        }
        unsafe { f(device, sem, alloc) };
    }
}

unsafe extern "C" fn import_fd(device: VkDevice, info: *const c_void) -> VkResult {
    // Only the stable VkImportSemaphoreFdInfoKHR prefix is inspected.
    #[repr(C)]
    struct Prefix {
        kind: i32,
        chain: *const c_void,
        semaphore: VkSemaphore,
    }
    type Import = unsafe extern "C" fn(VkDevice, *const c_void) -> VkResult;
    let Some((dev, f)) = (unsafe { next::<Import>(device, c"vkImportSemaphoreFdKHR") }) else {
        return -3;
    };
    let r = unsafe { f(device, info) };
    device_result(dev, r);
    if r == VK_SUCCESS
        && let Some(p) = unsafe { info.cast::<Prefix>().as_ref() }
    {
        let mut s = state();
        s.binaries.remove(&(dev, p.semaphore));
        s.signals.remove(&(dev, p.semaphore));
    }
    r
}

pub(super) unsafe fn submitted(
    dev: usize,
    queue: VkQueue,
    count: u32,
    submits: *const VkSubmitInfo,
    result: VkResult,
    mark: Option<FrameMark>,
) {
    device_result(dev, result);
    if result != VK_SUCCESS {
        // Driver failure did not submit the candidate. Be conservative about
        // previously tracked edges on this queue as well.
        state()
            .signals
            .retain(|&(d, _), s| d != dev || s.queue != queue as usize);
        return;
    }
    let Some(submits) = (unsafe { items(count, submits) }) else {
        return;
    };
    let mut s = state();
    if !s.rates.contains_key(&dev) {
        return;
    }
    for info in submits {
        let Some(waits) = (unsafe { items(info.waitSemaphoreCount, info.pWaitSemaphores) }) else {
            continue;
        };
        let Some(signals) = (unsafe { items(info.signalSemaphoreCount, info.pSignalSemaphores) })
        else {
            continue;
        };
        let Some(commands) = (unsafe { items(info.commandBufferCount, info.pCommandBuffers) })
        else {
            continue;
        };
        let ordered = s.same_frame_window(dev, mark);
        s.observe_submit(
            dev,
            queue as usize,
            waits,
            commands,
            signals,
            info.pNext.is_null() && ordered,
        );
    }
}

pub(super) unsafe fn submitted2(
    dev: usize,
    queue: VkQueue,
    count: u32,
    submits: *const VkSubmitInfo2,
    result: VkResult,
    mark: Option<FrameMark>,
) {
    device_result(dev, result);
    if result != VK_SUCCESS {
        state()
            .signals
            .retain(|&(d, _), s| d != dev || s.queue != queue as usize);
        return;
    }
    let Some(submits) = (unsafe { items(count, submits) }) else {
        return;
    };
    let mut s = state();
    if !s.rates.contains_key(&dev) {
        return;
    }
    for i in submits {
        let ordered = s.same_frame_window(dev, mark);
        unsafe { observe_submit2_info(&mut s, dev, queue as usize, i, ordered) };
    }
}

unsafe fn observe_submit2_info(s: &mut State, dev: usize, queue: usize, i: &VkSubmitInfo2, ordered: bool) {
    let Some(w) = (unsafe { items(i.waitSemaphoreInfoCount, i.pWaitSemaphoreInfos) }) else {
        return;
    };
    let Some(g) = (unsafe { items(i.signalSemaphoreInfoCount, i.pSignalSemaphoreInfos) })
    else {
        return;
    };
    let Some(c) = (unsafe { items(i.commandBufferInfoCount, i.pCommandBufferInfos) }) else {
        return;
    };
    let waits: Vec<_> = w.iter().map(|x| x.semaphore).collect();
    let signals: Vec<_> = g.iter().map(|x| x.semaphore).collect();
    let commands: Vec<_> = c.iter().map(|x| x.commandBuffer).collect();
    let eligible = ordered && i.sType == VK_STRUCTURE_TYPE_SUBMIT_INFO_2 && i.flags == 0 && i.pNext.is_null()
        && w.iter().chain(g).all(|p| p.sType == VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO
            && p.pNext.is_null() && p.deviceIndex == 0
            // Submit2 ignores value for binary payloads. Widen this path only
            // for a still-local binary seen on this exact logical device.
            && (p.value == 0 || s.binaries.contains(&(dev, p.semaphore))))
        // A later present dependency must have covered all graphics work,
        // not merely a narrow, unrelated signal stage.
        && g.iter().all(|p| p.stageMask & 0x0001_0000 != 0)
        && c.iter().all(|p| p.sType == VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO
            && p.pNext.is_null() && matches!(p.deviceMask, 0 | 1));
    s.observe_submit(dev, queue, &waits, &commands, &signals, eligible);
}

pub(super) unsafe fn presented(
    dev: usize,
    queue: VkQueue,
    info: &VkPresentInfoKHR,
    result: VkResult,
    proven_direct: bool,
    mark: Option<FrameMark>,
) {
    device_result(dev, result);
    let Some(waits) = (unsafe { items(info.waitSemaphoreCount, info.pWaitSemaphores) }) else {
        return;
    };
    let mut s = state();
    if !s.rates.contains_key(&dev) {
        return;
    }
    if info.swapchainCount != 1 || info.pSwapchains.is_null() || info.pImageIndices.is_null() {
        // A multi-chain/unknown present cannot be attributed. Conservatively
        // discard device-local samples; do not alter application state or permits.
        s.close_present_window(dev);
        s.signals.retain(|&(d, _), _| d != dev);
        let chains: HashSet<_> = s.chains.iter().filter_map(|(&(d, _), c)| (d == dev).then_some(c.generation)).collect();
        for id in chains { s.forget_frame_sample(id); }
        return;
    }
    let swapchain = unsafe { *info.pSwapchains };
    let image = unsafe { *info.pImageIndices };
    let global_accepted = matches!(result, VK_SUCCESS | VK_SUBOPTIMAL_KHR);
    let per_chain =
        (global_accepted && !info.pResults.is_null()).then(|| unsafe { *info.pResults });
    if matches!(result, VK_ERROR_OUT_OF_DATE_KHR | VK_ERROR_SURFACE_LOST_KHR)
        || per_chain
            .is_some_and(|r| matches!(r, VK_ERROR_OUT_OF_DATE_KHR | VK_ERROR_SURFACE_LOST_KHR))
    {
        s.retire(dev, swapchain);
    }
    let accepted = matches!(result, VK_SUCCESS | VK_SUBOPTIMAL_KHR)
        && per_chain.is_none_or(|r| matches!(r, VK_SUCCESS | VK_SUBOPTIMAL_KHR))
        && info.pNext.is_null()
        && proven_direct;
    s.observe_present(
        dev,
        queue as usize,
        waits,
        swapchain,
        image,
        accepted,
        crate::net::shared().connection_generation(),
        mark,
    );
}

pub(super) fn proc(name: &[u8]) -> Option<*const ()> {
    Some(match name {
        b"vkCreateShaderModule" => create_shader as *const (),
        b"vkDestroyShaderModule" => destroy_shader as *const (),
        b"vkCreateGraphicsPipelines" => create_graphics as *const (),
        b"vkDestroyPipeline" => destroy_graphics as *const (),
        b"vkCreateImageView" => create_view as *const (),
        b"vkDestroyImageView" => destroy_view as *const (),
        b"vkAllocateCommandBuffers" => allocate as *const (),
        b"vkFreeCommandBuffers" => free as *const (),
        b"vkDestroyCommandPool" => destroy_pool as *const (),
        b"vkResetCommandPool" => reset_pool as *const (),
        b"vkBeginCommandBuffer" => begin_command as *const (),
        b"vkEndCommandBuffer" => end_command as *const (),
        b"vkResetCommandBuffer" => reset_command as *const (),
        b"vkCmdBeginRendering" => begin_render as *const (),
        b"vkCmdBeginRenderingKHR" => begin_render_khr as *const (),
        b"vkCmdEndRendering" => end_render as *const (),
        b"vkCmdEndRenderingKHR" => end_render_khr as *const (),
        b"vkCmdBindPipeline" => bind as *const (),
        b"vkCmdBindShadersEXT" => bind_shader_objects as *const (),
        b"vkCmdSetFragmentShadingRateKHR" => set_application_rate as *const (),
        b"vkCmdDraw" => draw as *const (),
        b"vkCmdDrawIndexed" => draw_indexed as *const (),
        b"vkCreateSemaphore" => create_binary as *const (),
        b"vkDestroySemaphore" => destroy_binary as *const (),
        b"vkImportSemaphoreFdKHR" => import_fd as *const (),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn khr_count_retry_resets_headers_and_never_chooses_quarter_rate() {
        let mut calls = 0;
        let rates = query_rates(|count, list| {
            calls += 1;
            unsafe {
                if list.is_null() {
                    *count = 3;
                } else {
                    assert_eq!(*count, 3);
                    for n in 0..3 {
                        assert_eq!(
                            (*list.add(n)).sType,
                            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_KHR
                        );
                        assert!((*list.add(n)).pNext.is_null());
                    }
                    if calls == 2 {
                        *count = 1;
                        return VK_VRS_INCOMPLETE;
                    }
                    (*list).fragmentSize = VkExtent2D {
                        width: 2,
                        height: 2,
                    };
                    (*list).sampleCounts = 0x7f;
                    (*list.add(1)).fragmentSize = VkExtent2D {
                        width: 2,
                        height: 1,
                    };
                    (*list.add(1)).sampleCounts = 4;
                    (*list.add(2)).fragmentSize = VkExtent2D {
                        width: 1,
                        height: 2,
                    };
                    (*list.add(2)).sampleCounts = 1 | 4;
                }
            }
            VK_SUCCESS
        })
        .unwrap();
        assert_eq!(calls, 4);
        assert_eq!(rates.choose(1), Some(Rate(1, 2)));
        assert_eq!(rates.choose(4), Some(Rate(2, 1)));
        assert_eq!(rates.choose(2), None);
        assert_eq!(rates.choose(3), None);
    }

    #[test]
    fn extension_and_enabled_feature_are_independently_required() {
        let mut ci: VkDeviceCreateInfo = unsafe { std::mem::zeroed() };
        assert!(!unsafe { pipeline_rate_enabled(&ci) });
        let extensions = [c"VK_KHR_fragment_shading_rate".as_ptr()];
        ci.enabledExtensionCount = 1;
        ci.ppEnabledExtensionNames = extensions.as_ptr();
        assert!(!unsafe { pipeline_rate_enabled(&ci) });
        let mut features = VkPhysicalDeviceFragmentShadingRateFeaturesKHR {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR,
            pNext: ptr::null_mut(),
            pipelineFragmentShadingRate: 0,
            primitiveFragmentShadingRate: 1,
            attachmentFragmentShadingRate: 1,
        };
        ci.pNext = (&mut features as *mut VkPhysicalDeviceFragmentShadingRateFeaturesKHR).cast();
        assert!(!unsafe { pipeline_rate_enabled(&ci) });
        features.pipelineFragmentShadingRate = 1;
        assert!(unsafe { pipeline_rate_enabled(&ci) });
        ci.enabledExtensionCount = 0;
        assert!(!unsafe { pipeline_rate_enabled(&ci) });
    }

    #[test]
    fn app_owned_dynamic_or_static_vrs_is_detected_before_private_variant_creation() {
        let mut ci: VkGraphicsPipelineCreateInfo = unsafe { std::mem::zeroed() };
        assert!(!unsafe { pipeline_owns_rate(&ci) });
        let states = [0, VK_DYNAMIC_STATE_FRAGMENT_SHADING_RATE_KHR];
        let dynamic = VkPipelineDynamicStateCreateInfo {
            sType: 27,
            pNext: ptr::null(),
            flags: 0,
            dynamicStateCount: states.len() as u32,
            pDynamicStates: states.as_ptr(),
        };
        ci.pDynamicState = &dynamic;
        assert!(unsafe { pipeline_owns_rate(&ci) });
        ci.pDynamicState = ptr::null();
        let static_rate = VkPipelineFragmentShadingRateStateCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_PIPELINE_FRAGMENT_SHADING_RATE_STATE_CREATE_INFO_KHR,
            pNext: ptr::null(),
            fragmentSize: VkExtent2D {
                width: 1,
                height: 2,
            },
            combinerOps: [VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR; 2],
        };
        ci.pNext = (&static_rate as *const VkPipelineFragmentShadingRateStateCreateInfoKHR).cast();
        assert!(unsafe { pipeline_owns_rate(&ci) });
    }

    #[test]
    fn application_shading_rate_and_sample_builtins_are_not_compatible() {
        let mut shader = vec![0x0723_0203, 0, 0, 0, 0, (2 << 16) | 17, 1];
        assert!(simple_shader(&shader));
        shader.extend([(4 << 16) | 71, 1, 11, 4444]);
        assert!(!simple_shader(&shader));
        shader.truncate(7);
        shader.extend([(5 << 16) | 72, 1, 0, 11, 20]);
        assert!(!simple_shader(&shader));
    }

    fn fixture() -> (State, HalfRatePermit, DrawProof) {
        let permit = HalfRatePermit {
            connection_generation: 2,
            launch_generation: 3,
            output_generation: 4,
            request_id: 5,
            chain_generation: 6,
        };
        let target = Target {
            chain: 6,
            image_index: 1,
            format: 44,
        };
        let proof = DrawProof {
            permit,
            target,
            rate: Rate(2, 1),
        };
        let mut s = State::default();
        s.rates.insert(
            1,
            Rates {
                horizontal: 1,
                vertical: 0,
            },
        );
        s.chains.insert(
            (1, 7),
            Chain {
                generation: 6,
                surface: (1, 8),
                format: 44,
                targets_known: true,
            },
        );
        s.binaries.insert((1, 9));
        s.commands.insert(
            (1, 10),
            Command {
                ready: true,
                ..Command::default()
            },
        );
        assert_eq!(s.admit(permit), HalfRateAdmission::Armed);
        (s, permit, proof)
    }

    fn record(s: &mut State, proof: DrawProof) {
        let c = s.commands.get_mut(&(1, 10)).unwrap();
        c.reset();
        c.stamp(proof);
        c.ready = true;
    }

    #[test]
    fn w52_observation_never_authorizes_or_proves_a_draw() {
        let (mut s, permit, _) = fixture();
        s.withdraw(permit.chain_generation);
        assert_eq!(s.readback(6, None), Reason::NoObservedOpportunity);
        s.observe_pipeline(1, 88, 44);
        s.observe_pipeline(2, 89, 44);
        assert_eq!(s.readback(6, None), Reason::PrebuiltWithoutGrant);
        assert!(s.variants.is_empty() && s.permits.is_empty());
        assert_eq!(s.admit(permit), HalfRateAdmission::Armed);
        assert_eq!(s.readback(6, Some(permit)), Reason::PrebuiltWithoutGrant);
        s.observed.get_mut(&(1, 88)).unwrap().1 = Some(permit);
        assert_eq!(s.readback(6, Some(permit)), Reason::VariantFailed);
        let other = HalfRatePermit { request_id: 9, ..permit };
        assert_eq!(s.readback(6, Some(other)), Reason::Unknown);
        s.variants.insert((1, 88), Variant { pipeline: 999, format: 44,
            rate: Rate(2,1), permit });
        assert_eq!(s.readback(6, Some(permit)), Reason::WaitingForDraw);
        assert!(s.reserve_recording(permit, permit.connection_generation));
        assert_eq!(s.readback(6, Some(permit)), Reason::WaitingForDraw); // rollback debt alone is not a recorded draw
        let target = Target { chain: 6, image_index: 1, format: 44 };
        record(&mut s, DrawProof { permit, target, rate: Rate(2, 1) });
        assert_eq!(s.readback(6, Some(permit)), Reason::WaitingForSubmit);
        assert!(s.evidence.is_empty()); // no submit/present was observed
        s.withdraw(6);
        assert_eq!(s.readback(6, Some(permit)), Reason::Unknown);
        assert_eq!(s.observed.get(&(1,88)).unwrap().1, None);
        s.observed.remove(&(1,88));
        assert_eq!(s.readback(6, None), Reason::NoObservedOpportunity);
        s.observation_overflow.insert(1);
        assert_eq!(s.readback(6, None), Reason::Unknown);
        s.feature_disabled.insert(1);
        assert_eq!(s.readback(6, None), Reason::FeatureNotEnabled);
        s.disable_device(1);
        assert_eq!(s.readback(6, None), Reason::TargetUnknown);
        assert!(!s.observation_overflow.contains(&1));
    }

    #[test]
    fn w52_split_present_queue_requires_a_current_device_local_wait() {
        let (mut s, p, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(2, 22, &[9], 7, 1, true, 2, s.frame_mark(2));
        assert!(s.evidence.is_empty());
        s.observe_present(1, 22, &[9], 7, 1, true, 2, s.frame_mark(1));
        let e = s.evidence.pop_front().unwrap();
        assert_eq!((e.permit, e.covered_draws, e.image_index), (p, 1, 1));
        assert!(s.sample_current(p, e.submit_sequence));
        // Next present has no proved draw. Invalidate even the already-drained wire sample.
        s.observe_present(1, 22, &[], 7, 0, true, 2, s.frame_mark(1));
        assert!(!s.sample_current(p, e.submit_sequence));
    }

    #[test]
    fn w52_unwaited_alias_and_already_consumed_recording_do_not_cross_image_reuse() {
        let (mut s, _, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        s.binaries.insert((1, 12));
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9, 12], true);
        s.observe_present(1, 22, &[], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.signals.is_empty());
        s.observe_present(1, 22, &[12], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        assert!(s.signals.is_empty());
        // An eligible re-recording with the same raw handle can prove a new frame.
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 22, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert_eq!(s.evidence.len(), 1);
    }

    #[test]
    fn w52_late_callbacks_cannot_prove_a_present_already_in_flight() {
        let (mut s, _, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        let before_present = s.frame_mark(1);
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 22, &[9], 7, 1, true, 2, before_present);
        assert!(s.evidence.is_empty());
        // Producer that entered the driver before the crossed WSI boundary
        // cannot arm a late semaphore for a subsequent frame.
        let before_submit = before_present;
        assert!(!s.same_frame_window(1, before_submit));
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], s.same_frame_window(1, before_submit));
        assert!(s.signals.is_empty());
    }

    #[test]
    fn w52_recreated_handle_needs_new_grant_and_rejects_old_commands_and_leases() {
        let (mut s, old, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        let old_window = s.frame_mark(1);
        assert!(s.reserve_recording(old, old.connection_generation));
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        let new_chain = Chain { generation: 70, ..s.chains[&(1, 7)] };
        s.install_chain(1, 7, new_chain);
        assert!(!s.live(old) && s.signals.is_empty());
        assert!(!s.same_frame_window(1, old_window));
        assert_eq!(s.admit(old), HalfRateAdmission::NextLaunchRequired);
        let resized = HalfRatePermit { chain_generation: 70, request_id: 71, ..old };
        assert!(!s.live(resized)); // resize never grants on its own
        assert_eq!(s.admit(resized), HalfRateAdmission::NextLaunchRequired);
        let fresh = HalfRatePermit { launch_generation: 72, ..resized };
        assert_eq!(s.admit(fresh), HalfRateAdmission::Armed);
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 22, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        let fresh_draw = DrawProof { permit: fresh, target: Target {chain: 70, ..proof.target}, ..proof };
        assert!(s.reserve_recording(fresh, fresh.connection_generation));
        record(&mut s, fresh_draw);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 22, &[9], 7, 1, true, 2, s.frame_mark(1));
        let e = s.evidence.pop_front().unwrap();
        assert!(s.sample_current(fresh, e.submit_sequence));
        s.revoke(fresh.connection_generation);
        assert!(!s.sample_current(fresh, e.submit_sequence));
    }

    #[test]
    fn w52_undrawn_resize_can_rearm_but_a_disabled_feature_never_grants() {
        let (mut s, old, _) = fixture();
        let new = Chain { generation: 71, ..s.chains[&(1, 7)] };
        s.install_chain(1, 7, new);
        let fresh = HalfRatePermit { chain_generation: 71, request_id: 72, ..old };
        assert!(!s.live(old) && !s.live(fresh));
        assert_eq!(s.admit(old), HalfRateAdmission::StaleOrUnknownChain);
        let actual = s.rates.remove(&1).unwrap();
        s.feature_disabled.insert(1);
        assert_eq!(s.readback(71, None), Reason::FeatureNotEnabled);
        assert_eq!(s.admit(fresh), HalfRateAdmission::Unsupported);
        s.feature_disabled.remove(&1);
        s.rates.insert(1, Rates::default());
        assert_eq!(s.readback(71, None), Reason::RateUnavailable);
        assert_eq!(s.admit(fresh), HalfRateAdmission::Unsupported);
        s.rates.insert(1, actual);
        assert_eq!(s.admit(fresh), HalfRateAdmission::Armed);
        let old_mark = s.frame_mark(1);
        s.disable_device(1);
        assert!(!s.live(fresh) && !s.same_frame_window(1, old_mark));
        s.rates.insert(1, actual);
        s.install_chain(1, 7, Chain { generation: 73, ..new });
        assert!(!s.same_frame_window(1, old_mark) && s.evidence.is_empty());
    }

    #[test]
    fn w52_reset_after_record_does_not_report_waiting_for_a_dead_submit() {
        let (mut s, p, proof) = fixture();
        s.variants.insert((1, 88), Variant { pipeline: 888, format: 44, rate: Rate(2, 1), permit: p });
        assert!(s.reserve_recording(p, p.connection_generation));
        record(&mut s, proof);
        assert_eq!(s.readback(6, Some(p)), Reason::WaitingForSubmit);
        s.commands.get_mut(&(1, 10)).unwrap().reset();
        assert_eq!(s.readback(6, Some(p)), Reason::WaitingForDraw);
        s.revoke(p.connection_generation);
        assert_eq!(s.admit(p), HalfRateAdmission::NextLaunchRequired); // still never promise a GPU rollback
    }

    #[test]
    fn w38_undrawn_grant_releases_and_only_its_exact_scope_variant_rearms() {
        let (mut s, permit, _) = fixture();
        let variant = Variant { pipeline: 888, format: 44, rate: Rate(2, 1), permit };
        let other = HalfRatePermit { output_generation: 77, ..permit };
        s.variants.insert((1, 88), variant);
        s.variants.insert((1, 89), Variant { permit: other, ..variant });
        s.variants.insert((2, 88), variant);
        assert!(!s.reserve_recording(permit, 77)); // disconnected before the final bind gate
        s.revoke(permit.connection_generation);
        assert!(!s.live(permit));
        assert!(!s.retired_launches.contains(&permit.launch_generation));
        let fresh = HalfRatePermit { request_id: permit.request_id + 1, ..permit };
        assert_eq!(s.admit(fresh), HalfRateAdmission::Armed);
        assert_eq!(s.variants[&(1, 88)].permit, fresh);
        assert_eq!(s.variants[&(1, 89)].permit, other);
        assert_eq!(s.variants[&(2, 88)].permit, permit);
        assert!(!s.reserve_recording(permit, fresh.connection_generation));
        assert!(s.reserve_recording(fresh, fresh.connection_generation));
        // Retirement may race the driver bind before post-draw evidence is stamped.
        s.retire(1, 7);
        assert!(s.retired_launches.contains(&fresh.launch_generation));
        assert_eq!(s.admit(fresh), HalfRateAdmission::NextLaunchRequired);
        assert!(s.evidence.is_empty());
    }

    #[test]
    fn w38_missing_or_ambiguous_native_image_index_never_arms() {
        for invalid in [&[][..], &[1, 0][..], &[9, 9][..]] {
            assert!(!known_image_indices(invalid));
        }
        assert!(known_image_indices(&[3, 2]));
        let (mut s, permit, _) = fixture();
        s.revoke(permit.connection_generation);
        s.chains.get_mut(&(1, 7)).unwrap().targets_known = false;
        assert_eq!(s.admit(permit), HalfRateAdmission::Unsupported);
        assert!(!s.live(permit));
    }

    #[test]
    fn w38_rejected_present_or_intermediate_wait_consumes_all_submit_aliases() {
        let (mut s, _, proof) = fixture();
        s.binaries.insert((1, 12));
        let cb = 10 as VkCommandBuffer;
        for (image, accepted) in [(1, false), (0, true)] {
            record(&mut s, proof);
            s.observe_submit(1, 11, &[], &[cb], &[9, 12], true);
            s.observe_present(1, 11, &[9], 7, image, accepted, 2, s.frame_mark(1));
            s.observe_present(1, 11, &[12], 7, 1, true, 2, s.frame_mark(1));
            assert!(s.evidence.is_empty());
        }
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9, 12], true);
        s.observe_submit(1, 11, &[9], &[], &[], false);
        s.observe_present(1, 11, &[12], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9, 12], true);
        s.observe_present(1, 11, &[9,12], 7, 1, true, 2, s.frame_mark(1));
        assert_eq!(s.evidence.len(), 1);
    }

    #[test]
    fn no_success_without_draw_submit_and_matching_accepted_present() {
        let (mut s, _, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        // A rejected/unknown submit must not promote a draw.
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], false);
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 11, &[9], 7, 0, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 11, &[9], 7, 1, false, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        record(&mut s, proof);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        let e = s.evidence.pop_front().unwrap();
        assert_eq!(e.permit, proof.permit);
        assert_eq!(
            (e.fragment_width, e.fragment_height, e.covered_draws),
            (2, 1, 1)
        );
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
    }

    #[test]
    fn w43_only_default_or_explicit_local_binary_semaphore_is_evidence() {
        let make = |p_next, flags| VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, pNext: p_next, flags,
        };
        let typed = |semaphore_type, initial, next| VkSemaphoreTypeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, pNext: next,
            semaphoreType: semaphore_type, initialValue: initial,
        };
        let foreign = VkBaseInStructure { sType: 0, pNext: ptr::null() };
        let other = ptr::addr_of!(foreign).cast();
        let binary = typed(VK_SEMAPHORE_TYPE_BINARY, 0, ptr::null());
        let timeline = typed(1, 0, ptr::null());
        let tagged = typed(VK_SEMAPHORE_TYPE_BINARY, 0, other);
        let nonzero = typed(VK_SEMAPHORE_TYPE_BINARY, 1, ptr::null());
        let explicit = ptr::addr_of!(binary).cast();
        assert!(unsafe { local_binary_create(&make(ptr::null(), 0)) });
        assert!(unsafe { local_binary_create(&make(explicit, 0)) });
        for p in [ptr::addr_of!(timeline).cast(), other, ptr::addr_of!(tagged).cast(),
                  ptr::addr_of!(nonzero).cast()] {
            assert!(!unsafe { local_binary_create(&make(p, 0)) });
        }
        assert!(!unsafe { local_binary_create(&make(explicit, 1)) });
        assert!(!unsafe { local_binary_create(ptr::null()) });
    }

    #[test]
    fn w43_submit2_ignored_binary_values_preserve_exact_draw_and_present_proof() {
        let (mut s, permit, proof) = fixture();
        // Same numerical wait handle on the wrong device must not qualify.
        s.binaries.insert((2, 77));
        let submit = |s: &mut State, stage_mask, image| {
            let sem = |id, value, mask| VkSemaphoreSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, pNext: ptr::null(),
                semaphore: id, value, stageMask: mask, deviceIndex: 0,
            };
            let wait = sem(77, 123, 0x10000);
            let signal = sem(9, 456, stage_mask);
            let cmd = VkCommandBufferSubmitInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO, pNext: ptr::null(),
                commandBuffer: 10 as VkCommandBuffer, deviceMask: 1,
            };
            let info = VkSubmitInfo2 {
                sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2, pNext: ptr::null(), flags: 0,
                waitSemaphoreInfoCount: 1, pWaitSemaphoreInfos: &wait,
                commandBufferInfoCount: 1, pCommandBufferInfos: &cmd,
                signalSemaphoreInfoCount: 1, pSignalSemaphoreInfos: &signal,
            };
            record(s, proof);
            unsafe { observe_submit2_info(s, 1, 11, &info, true) };
            s.observe_present(1, 11, &[9], 7, image, true, permit.connection_generation, s.frame_mark(1));
            s.evidence.pop_front()
        };
        s.commands.get_mut(&(1, 10)).unwrap().stamp(proof);
        assert!(submit(&mut s, 0x10000, 1).is_none());
        s.binaries.insert((1, 77));
        assert!(submit(&mut s, 0x1, 1).is_none()); // narrow signal stage
        assert!(submit(&mut s, 0x10000, 0).is_none()); // different image
        let receipt = submit(&mut s, 0x10000, 1).unwrap();
        assert_eq!(receipt.permit, permit);
        assert_eq!(receipt.covered_draws, 1);
        s.binaries.remove(&(1, 9)); // import/destroy retired the proof source
        assert!(submit(&mut s, 0x10000, 1).is_none());
    }

    #[test]
    fn real_submit_result_gates_signal_proof_in_synthetic_dispatch() {
        let (mut mock, _, proof) = fixture();
        let dev = 22_004;
        let queue = 11 as VkQueue;
        let cb = 10 as VkCommandBuffer;
        let signal = 9;
        let mut command = mock.commands.remove(&(1, 10)).unwrap();
        command.stamp(proof);
        {
            let mut s = state();
            s.rates.insert(dev, mock.rates[&1]);
            s.binaries.insert((dev, signal));
            s.commands.insert((dev, 10), command);
            s.permits
                .insert(proof.permit.chain_generation, proof.permit);
        }
        let info = VkSubmitInfo {
            sType: 4,
            pNext: ptr::null(),
            waitSemaphoreCount: 0,
            pWaitSemaphores: ptr::null(),
            pWaitDstStageMask: ptr::null(),
            commandBufferCount: 1,
            pCommandBuffers: &cb,
            signalSemaphoreCount: 1,
            pSignalSemaphores: &signal,
        };
        unsafe { submitted(dev, queue, 1, &info, -3, frame_mark(dev)) };
        assert!(!state().signals.contains_key(&(dev, signal)));
        unsafe { submitted(dev, queue, 1, &info, VK_SUCCESS, frame_mark(dev)) };
        assert!(state().signals.contains_key(&(dev, signal)));
        unsafe { submitted(dev, queue, 1, &info, VK_VRS_DEVICE_LOST, frame_mark(dev)) };
        let mut s = state();
        assert!(!s.signals.contains_key(&(dev, signal)));
        s.permits.remove(&proof.permit.chain_generation);
    }

    #[test]
    fn revoked_and_recreated_swapchain_cannot_accept_old_proof() {
        let (mut s, permit, proof) = fixture();
        let cb = 10 as VkCommandBuffer;
        s.commands.get_mut(&(1, 10)).unwrap().stamp(proof);
        // The real draw reserves rollback debt before calling the driver.
        assert!(s.reserve_recording(permit, permit.connection_generation));
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.revoke(permit.connection_generation);
        assert_eq!(s.admit(permit), HalfRateAdmission::NextLaunchRequired);
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        s.retire(1, 7);
        s.chains.insert(
            (1, 7),
            Chain {
                generation: 66,
                surface: (1, 8),
                format: 44,
                targets_known: true,
            },
        );
        assert_eq!(s.admit(permit), HalfRateAdmission::NextLaunchRequired);
        let blocked = HalfRatePermit {
            chain_generation: 66,
            ..permit
        };
        assert_eq!(s.admit(blocked), HalfRateAdmission::NextLaunchRequired);
        let fresh = HalfRatePermit {
            chain_generation: 66,
            launch_generation: 13,
            ..permit
        };
        assert_eq!(s.admit(fresh), HalfRateAdmission::Armed);
        s.observe_submit(1, 11, &[], &[cb], &[9], true);
        s.observe_present(1, 11, &[9], 7, 1, true, 2, s.frame_mark(1));
        assert!(s.evidence.is_empty());
        s.disable_device(1);
        assert!(!s.live(fresh));
    }
}
