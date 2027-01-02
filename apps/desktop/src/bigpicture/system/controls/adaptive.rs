//! Session-only automatic backlight admission. No device access here.
use super::*;
use std::sync::Weak;

// Account, actor login, native UI login generation, wake. Output generation
// is independently measured by the authenticated display broker.
pub(in crate::bigpicture) type AmbientOwner = (u64, u64, u64, u64);
const HEARTBEAT: Duration = Duration::from_millis(750);
const DELTA: u8 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PanelIdentity(pub(super) [(u64, u64); 4]);

#[derive(Clone)]
pub(super) struct Panel {
    pub(super) key: Backlight,
    pub(super) raw: u32,
    pub(super) identity: PanelIdentity,
    pub(super) native: Option<Arc<host::PinnedAdaptivePanel>>,
}
impl Panel {
    fn agrees(&self, light: Option<&Light>) -> bool {
        light.is_some_and(|l| {
            l.id == self.key
                && l.raw == self.raw
                && l.writable
                && self.raw > 0
                && self.raw <= self.key.max
        })
    }
}

#[derive(Clone)]
pub(super) struct Probe {
    pub(super) sampled: Instant,
    pub(super) source: ambient_light::Source,
    pub(super) panel: Panel,
}
#[derive(Clone)]
struct Session {
    owner: AmbientOwner,
    output: u64,
    route: u64,
    panel: PanelIdentity,
    // Keep the original directly-open authorized object pinned for the
    // whole session. A same-number inode cannot be recycled after removal
    // while this FD is held. Later probes may only confirm this identity.
    pinned: Panel,
    source: ambient_light::Source,
    serial: u64,
    // Proof starts before a future accepted broker observation, not on every
    // repaint. Missing or pending broker data never grants a write.
    began: Instant,
    recovered_at: Option<Instant>,
    last_sample: Option<Instant>,
    source_generation: Option<u64>,
}
#[derive(Clone)]
pub(super) struct ReadPermit {
    pub(super) owner: AmbientOwner,
    pub(super) ticket: u64,
    pub(super) shared: Weak<(Mutex<super::State>, Condvar)>,
}
impl ReadPermit {
    pub(super) fn live(&self) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let Ok(s) = shared.0.try_lock() else {
            return false;
        };
        !s.shutdown
            && !s.unavailable
            && s.current()
            && s.adaptive.owner_live(self.owner, Instant::now())
            && s.ambient.pending_matches(self.ticket)
    }
}
#[derive(Clone)]
pub(super) struct WriteTicket {
    pub(super) panel: Panel,
    pub(super) desired: u32,
    pub(super) percent: u8,
    owner: AmbientOwner,
    output: u64,
    route: u64,
    observation: u64,
    session: u64,
    fence: u64,
    source_generation: u64,
    source: ambient_light::Source,
    sampled: Instant,
    began: Instant,
    shared: Weak<(Mutex<super::State>, Condvar)>,
}
impl WriteTicket {
    // Called by the actual worker immediately before the pinned FD write
    // and again before considering the readback a confirmed outcome. The
    // controls lock joins the active job, original observation/raw and
    // revocable session. The broker independently joins color/mode under
    // its own read lock. Never hold either across device I/O.
    pub(super) fn live(&self) -> bool {
        self.live_with(Instant::now(), || {
            crate::odin_sway::feedback::live_ambient_sdr_generation(self.owner.3, Some(self.began))
                .filter(|_| !crate::bigpicture::color_pass::live_output_hdr_active())
        })
    }
    fn live_with(&self, now: Instant, display: impl FnOnce() -> Option<u64>) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let Ok(s) = shared.0.try_lock() else {
            return false;
        };
        self.active_in(&s, now) && display() == Some(self.output)
    }

    pub(super) fn still_owned(&self, s: &super::State, now: Instant) -> bool {
        s.adaptive.fence == self.fence
            && s.adaptive.session.as_ref().is_some_and(|v| v.serial == self.session)
            && s.adaptive.owner_live(self.owner, now)
    }

    // Sorting a receipt is not permission to write. The worker still checks
    // the live display broker, pinned panel, exact old sample and its deadline.
    pub(super) fn can_order_receipt(&self, s: &super::State, r: &super::AmbientReceipt) -> bool {
        self.active_in(s, r.received)
            && r.at > self.sampled
            && r.received.checked_duration_since(r.at)
                .is_some_and(|age| age < ambient_light::PROBE_BUDGET)
            && r.sample.is_ok_and(|v| v.source == self.source && v.lux.is_finite() && v.lux >= 0.0)
            && r.panel.as_ref().is_some_and(|p| p.identity == self.panel.identity
                && p.key == self.panel.key && (p.raw == self.panel.raw || p.raw == self.desired))
    }

    fn active_in(&self, s: &super::State, now: Instant) -> bool {
        let Some(session) = s.adaptive.session.as_ref() else {
            return false;
        };
        let active = s
            .active_fast
            .adaptive_light
            .as_ref()
            .or(s.active.adaptive_light.as_ref());
        !s.shutdown
            && !s.unavailable
            && s.current()
            && active.is_some_and(|t| t.session == self.session && t.sampled == self.sampled)
            && session.serial == self.session
            && session.owner == self.owner
            && s.adaptive.fence == self.fence
            && session.output == self.output
            && session.route == self.route
            && session.panel == self.panel.identity
            && session.source == self.source
            && session.source_generation == Some(self.source_generation)
            && s.adaptive.owner_live(self.owner, now)
            && s.adaptive.output == Some(self.output)
            && s.light_route_revision == self.route
            && s.light_observation_revision == self.observation
            && self.panel.agrees(s.report.light.as_ref())
            && s.ambient
                .adaptive_sample(now)
                .is_some_and(|(source, sample, stable)| {
                    stable
                        && source == self.source
                        && sample.sampled_at == self.sampled
                        && sample.source_generation == self.source_generation
                })
    }
}

#[derive(Default)]
pub(super) struct Adaptive {
    owner: Option<(AmbientOwner, Instant)>,
    output: Option<u64>,
    session: Option<Session>,
    serial: u64,
    fence: u64,
    pub(super) probe: Option<Probe>,
    pub(super) unconfirmed: bool,
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct View {
    pub(in crate::bigpicture) mode_token: (u64, bool),
    pub(in crate::bigpicture) on: bool,
    pub(in crate::bigpicture) enabled: bool,
    pub(in crate::bigpicture) pending: bool,
    pub(in crate::bigpicture) unconfirmed: bool,
    pub(in crate::bigpicture) panel_proven: bool,
    pub(in crate::bigpicture) panel_observed: bool,
    pub(in crate::bigpicture) output_proven: bool,
    pub(in crate::bigpicture) sample: AmbientLightView,
}
impl Adaptive {
    pub(super) fn owner_live(&self, owner: AmbientOwner, now: Instant) -> bool {
        owner.0 != 0
            && owner.1 != 0
            && owner.2 != 0
            && self
                .owner
                .is_some_and(|(current, until)| current == owner && now < until)
    }
    pub(super) fn has_session(&self) -> bool {
        self.session.is_some()
    }
    pub(super) fn accepts_probe(&self, source: ambient_light::Source, generation: u64, panel: &Panel) -> bool {
        self.session.as_ref().is_none_or(|s| s.source == source && s.panel == panel.identity
            && s.pinned.key == panel.key && s.source_generation.is_none_or(|g| g == generation))
    }
    pub(super) fn mode_token(&self) -> (u64, bool) {
        (self.serial, self.has_session())
    }
    pub(super) fn owner(&self) -> Option<AmbientOwner> {
        self.owner.map(|(owner, _)| owner)
    }
    pub(super) fn began(&self) -> Option<Instant> {
        self.session.as_ref().map(|s| s.began)
    }
    pub(super) fn clear_owner(&mut self) {
        self.retire();
        self.owner = None;
        self.output = None;
    }
    pub(super) fn route_matches(&self, route: u64) -> bool {
        self.session.as_ref().is_none_or(|s| s.route == route)
    }
    // No implicit resume on actual owner/focus/wake or output-generation
    // replacement. Unknown output temporarily prevents all writes; a fresh
    // same-generation proof and newly stable samples must recover.
    pub(super) fn foreground(
        &mut self,
        owner: Option<AmbientOwner>,
        output: Option<u64>,
        now: Instant,
    ) -> bool {
        let previous = self.owner.map(|(owner, _)| owner);
        if owner.is_none()
            || owner != previous
            || self.owner.is_some_and(|(_, until)| now >= until)
            || self
                .session
                .as_ref()
                .is_some_and(|s| output.is_some_and(|g| g != s.output))
        {
            self.retire();
            self.owner = None;
            self.output = None;
            if let Some(owner) = owner {
                self.owner = Some((owner, now + HEARTBEAT));
                self.output = output;
            }
            return true;
        }
        self.owner = owner.map(|o| (o, now + HEARTBEAT));
        let lost = self.output.is_some() && output.is_none();
        if self.output.is_none() && output.is_some()
            && let Some(session) = self.session.as_mut()
        {
            // A bounded refresh preserves this session, not the authority of
            // observations captured before its display proof returned.
            session.recovered_at = Some(now);
        }
        self.output = output;
        if lost {
            self.fence = self.fence.saturating_add(1);
        }
        lost
    }
    pub(super) fn retire(&mut self) {
        self.session = None;
        self.fence = self.fence.saturating_add(1);
        self.probe = None;
        self.unconfirmed = false;
    }
    pub(super) fn stop(&mut self) {
        self.session = None;
        self.fence = self.fence.saturating_add(1);
        self.unconfirmed = false;
    }
    fn ready(
        &self,
        s: &super::State,
        owner: AmbientOwner,
        output: Option<u64>,
        now: Instant,
    ) -> bool {
        self.owner_live(owner, now)
            && output.is_some_and(|g| g != 0 && Some(g) == self.output)
            && self.probe.as_ref().is_some_and(|p| {
                p.panel.agrees(s.report.light.as_ref())
                    && s.ambient
                        .adaptive_sample(now)
                        .is_some_and(|(src, sample, _)| {
                            src == p.source && sample.sampled_at == p.sampled
                        })
            })
            && s.light_route_revision != 0
            && s.light_observation_revision != 0
            && !s.has_light_work()
            && !s.shutdown
            && !s.unavailable
            && s.current()
    }
    pub(super) fn view(
        &self,
        s: &super::State,
        owner: AmbientOwner,
        output: Option<u64>,
        now: Instant,
    ) -> View {
        let on =
            self.owner_live(owner, now) && self.session.as_ref().is_some_and(|v| v.owner == owner);
        let sample = if s.unavailable {
            AmbientLightView::Unavailable(AmbientIssue::ReadFailed)
        } else if self.owner_live(owner, now) && s.current() && !s.shutdown {
            s.ambient.view(now)
        } else {
            AmbientLightView::Unavailable(AmbientIssue::Stale)
        };
        View {
            mode_token: self.mode_token(),
            on,
            enabled: on || self.ready(s, owner, output, now),
            pending: on && s.has_light_work(),
            unconfirmed: on && self.unconfirmed,
            panel_proven: self
                .probe
                .as_ref()
                .is_some_and(|p| p.panel.agrees(s.report.light.as_ref())),
            panel_observed: self.probe.is_some(),
            output_proven: output.is_some(),
            sample,
        }
    }
    pub(super) fn begin(
        &mut self,
        s: &super::State,
        owner: AmbientOwner,
        output: Option<u64>,
        now: Instant,
    ) -> bool {
        let proof = crate::odin_sway::feedback::live_ambient_sdr_generation(owner.3, None)
            .filter(|_| !crate::bigpicture::color_pass::live_output_hdr_active());
        self.begin_with(s, owner, output, now, proof)
    }
    fn begin_with(
        &mut self,
        s: &super::State,
        owner: AmbientOwner,
        output: Option<u64>,
        now: Instant,
        proof: Option<u64>,
    ) -> bool {
        if !self.ready(s, owner, output, now) || proof != output {
            return false;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            return false;
        };
        let Some(p) = self.probe.as_ref() else {
            return false;
        };
        self.serial = serial;
        self.session = Some(Session {
            owner,
            output: output.unwrap(),
            route: s.light_route_revision,
            panel: p.panel.identity,
            pinned: p.panel.clone(),
            source: p.source,
            serial,
            began: now,
            recovered_at: None,
            last_sample: None,
            source_generation: None,
        });
        self.probe = None;
        self.unconfirmed = false;
        true
    }
    pub(super) fn ticket(
        &mut self,
        s: &super::State,
        shared: &Shared,
        now: Instant,
    ) -> Option<WriteTicket> {
        let session = self.session.as_ref()?;
        let proof = crate::odin_sway::feedback::live_ambient_sdr_generation(
            session.owner.3,
            Some(session.began),
        )
        .filter(|_| !crate::bigpicture::color_pass::live_output_hdr_active());
        self.ticket_with(s, shared, now, proof)
    }
    fn ticket_with(
        &mut self,
        s: &super::State,
        shared: &Shared,
        now: Instant,
        proof: Option<u64>,
    ) -> Option<WriteTicket> {
        let mut session = self.session.clone()?;
        if !self.owner_live(session.owner, now)
            || self.output != Some(session.output)
            || s.has_light_work()
            || s.light_route_revision != session.route
            || !s.current()
            || s.shutdown
            || s.unavailable
        {
            return None;
        }
        let (source, sample, stable) = s.ambient.adaptive_sample(now)?;
        let p = self.probe.as_ref()?;
        if source != session.source
            || p.source != source
            || p.panel.identity != session.panel
            || s.light_route_revision != session.route
        {
            self.retire();
            return None;
        }
        if session
            .source_generation
            .is_some_and(|g| g != sample.source_generation)
            || self.fence == u64::MAX
        {
            self.retire();
            return None;
        }
        if sample.sampled_at >= session.began && session.source_generation.is_none() {
            session.source_generation = Some(sample.source_generation);
            self.session = Some(session.clone());
        }
        if sample.sampled_at != p.sampled
            || sample.sampled_at < session.began
            || !stable
            || session.recovered_at.is_some_and(|after| !s.ambient.corroborated_after(after))
            || session.last_sample == Some(sample.sampled_at)
            || !p.panel.agrees(s.report.light.as_ref())
            || proof != Some(session.output)
        {
            return None;
        }
        let percent = sample.suggested_percent?;
        session.recovered_at = None;
        session.last_sample = Some(sample.sampled_at);
        self.session = Some(session.clone());
        let current = s.report.light.as_ref()?.percent();
        if current.abs_diff(percent) < DELTA {
            return None;
        }
        let desired = p.panel.key.raw_target(percent);
        if desired == p.panel.raw {
            return None;
        }
        let mut pinned = session.pinned.clone();
        pinned.raw = p.panel.raw;
        Some(WriteTicket {
            panel: pinned,
            desired,
            percent,
            owner: session.owner,
            output: session.output,
            route: session.route,
            observation: s.light_observation_revision,
            session: session.serial,
            fence: self.fence,
            source_generation: sample.source_generation,
            source,
            sampled: sample.sampled_at,
            began: session.began,
            shared: Arc::downgrade(shared),
        })
    }
    pub(super) fn complete(&mut self, t: &WriteTicket, confirmed: bool) {
        if self.fence == t.fence && self.session.as_ref().is_some_and(|s| s.serial == t.session) {
            self.unconfirmed = !confirmed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OWNER: AmbientOwner = (7, 11, 13, 17);
    const SOURCE: ambient_light::Source = ambient_light::Source {
        directory: (2, 3),
        attribute: (2, 4),
        calibration: None,
    };
    const OUTPUT: u64 = 19;

    fn fake_panel() -> Panel {
        Panel {
            key: Backlight {
                path: PathBuf::from("synthetic-dsi"),
                max: 100,
            },
            raw: 50,
            identity: PanelIdentity([(1, 2), (1, 3), (1, 4), (1, 5)]),
            native: None,
        }
    }
    fn light(panel: &Panel) -> Light {
        Light {
            id: panel.key.clone(),
            raw: panel.raw,
            writable: true,
        }
    }
    fn sample(
        s: &mut super::super::State,
        at: Instant,
        source: ambient_light::Source,
        lux: f64,
        panel: &Panel,
    ) {
        let id = s.ambient.request(at).unwrap();
        s.ambient.complete(
            id,
            at,
            at + Duration::from_millis(1),
            Ok(ambient_light::Sample { source, lux }),
        );
        s.adaptive.probe = Some(Probe {
            sampled: at,
            source,
            panel: panel.clone(),
        });
    }
    fn admit(s: &mut super::super::State, now: Instant, proof: Option<u64>) -> bool {
        let mut policy = std::mem::take(&mut s.adaptive);
        let ok = policy.begin_with(s, OWNER, Some(OUTPUT), now, proof);
        s.adaptive = policy;
        if ok {
            s.ambient.invalidate();
        }
        ok
    }
    fn ticket(
        s: &mut super::super::State,
        shared: &Shared,
        now: Instant,
        proof: Option<u64>,
    ) -> Option<WriteTicket> {
        let mut policy = std::mem::take(&mut s.adaptive);
        let result = policy.ticket_with(s, shared, now, proof);
        s.adaptive = policy;
        result
    }
    fn renew(s: &mut super::super::State, start: Instant, end: Instant) {
        let mut now = start;
        while now < end {
            now = (now + Duration::from_millis(400)).min(end);
            assert!(!s.adaptive.foreground(Some(OWNER), Some(OUTPUT), now));
        }
    }
    fn fixture() -> (Shared, Instant, Panel) {
        fixture_at(Instant::now())
    }
    fn fixture_at(now: Instant) -> (Shared, Instant, Panel) {
        let shared = Shared::default();
        let panel = fake_panel();
        let mut s = shared.0.lock().unwrap();
        s.report.light = Some(light(&panel));
        s.light_observation_revision = 1;
        s.light_route_revision = 2;
        assert!(s.adaptive.foreground(Some(OWNER), Some(OUTPUT), now));
        sample(&mut s, now, SOURCE, 0.0, &panel);
        let observed = s
            .adaptive
            .view(&s, OWNER, Some(OUTPUT), now + Duration::from_millis(2));
        assert!(!observed.on && observed.enabled);
        assert!(matches!(observed.sample,AmbientLightView::Observed(v) if v.lux==0.0));
        assert!(
            ticket(
                &mut s,
                &shared,
                now + Duration::from_millis(2),
                Some(OUTPUT)
            )
            .is_none()
        );
        drop(s);
        (shared, now, panel)
    }
    fn stable_ticket(shared: &Shared, t0: Instant, panel: &Panel) -> (WriteTicket, Instant) {
        let mut s = shared.0.lock().unwrap();
        let start = t0 + Duration::from_millis(2);
        assert!(!admit(&mut s, start, None));
        assert!(admit(&mut s, start, Some(OUTPUT)));
        assert!(s.adaptive.has_session());
        let a = start + Duration::from_millis(10);
        renew(&mut s, t0, a);
        sample(&mut s, a, SOURCE, 0.0, panel);
        assert!(ticket(&mut s, shared, a + Duration::from_millis(2), Some(OUTPUT)).is_none());
        let b = a + Duration::from_secs(2);
        renew(&mut s, a, b);
        sample(&mut s, b, SOURCE, 0.0, panel);
        let now = b + Duration::from_millis(2);
        assert!(ticket(&mut s, shared, now, None).is_none());
        let latest = ticket(&mut s, shared, now, Some(OUTPUT)).unwrap();
        assert_eq!(latest.desired, 12);
        assert!(ticket(&mut s, shared, now, Some(OUTPUT)).is_none());
        (latest, now)
    }
    fn queue(s: &mut super::super::State, t: &WriteTicket, now: Instant) {
        s.queued.light = Some((t.panel.key.clone(), t.percent));
        s.queued.light_seen_raw = Some(t.panel.raw);
        s.queued.light_queued_at = Some(now);
        s.queued.adaptive_light = Some(t.clone());
    }

    struct Fake {
        light: Light,
        writes: usize,
        wrong_readback: bool,
    }
    impl Backend for Fake {
        fn audio(&mut self) -> Option<Audio> {
            None
        }
        fn set_volume(&mut self, _: &Target, _: u8) -> bool {
            false
        }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool {
            false
        }
        fn select(&mut self, _: &Target) -> bool {
            false
        }
        fn light(&mut self) -> Option<Light> {
            Some(self.light.clone())
        }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool {
            panic!("adaptive may not fall back to manual/path write")
        }
        fn set_adaptive_light(&mut self, t: &WriteTicket, valid: &dyn Fn() -> bool) -> bool {
            if !valid() {
                return false;
            }
            self.writes += 1;
            if !self.wrong_readback {
                self.light.raw = t.desired;
            }
            true
        }
        fn telemetry(&mut self) -> Health {
            Health::default()
        }
    }


    #[test]
    fn w53_m46d_ambient_same_output_refresh_needs_new_corroboration() {
        for first_lux in [0.0, 100_000.0] {
            let (shared, t0, panel) = fixture();
            let mut s = shared.0.lock().unwrap();
            let start = t0 + Duration::from_millis(2);
            assert!(admit(&mut s, start, Some(OUTPUT)));
            let a = start + Duration::from_millis(10);
            renew(&mut s, t0, a);
            sample(&mut s, a, SOURCE, 0.0, &panel);
            let b = a + Duration::from_secs(2);
            renew(&mut s, a, b);
            sample(&mut s, b, SOURCE, 0.0, &panel);

            // No authorised write before the display proof comes back.
            assert!(ticket(&mut s, &shared, b + Duration::from_millis(2), None).is_none());
            let before_gap = b + Duration::from_millis(1600);
            renew(&mut s, b, before_gap);
            let gap = before_gap + Duration::from_millis(200);
            assert!(s.adaptive.foreground(Some(OWNER), None, gap));

            // Still the same physical panel and lux source. Merely completing
            // another sensor poll while display feedback is absent cannot grant
            // a write as soon as the same display generation returns.
            let in_gap = b + Duration::from_secs(2);
            sample(&mut s, in_gap, SOURCE, 0.0, &panel);
            let resume = in_gap + Duration::from_millis(2);
            assert!(!s.adaptive.foreground(Some(OWNER), Some(OUTPUT), resume));
            assert!(s.adaptive.has_session());
            assert_eq!(s.report.light.as_ref().unwrap().raw, 50);
            assert!(ticket(&mut s, &shared, resume, Some(OUTPUT)).is_none(), "sample captured during the gap");

            let first = in_gap + Duration::from_secs(2);
            renew(&mut s, resume, first);
            sample(&mut s, first, SOURCE, first_lux, &panel);
            assert!(ticket(&mut s, &shared, first + Duration::from_millis(2), Some(OUTPUT)).is_none());
            let second = first + Duration::from_secs(2);
            renew(&mut s, first, second);
            sample(&mut s, second, SOURCE, 0.0, &panel);
            let resumed = ticket(&mut s, &shared, second + Duration::from_millis(2), Some(OUTPUT));
            let write = if first_lux == 0.0 {
                resumed.expect("two agreeing post-recovery observations")
            } else {
                assert!(resumed.is_none(), "disagreeing observations cannot renew write authority");
                let third = second + Duration::from_secs(2);
                renew(&mut s, second, third);
                sample(&mut s, third, SOURCE, 0.0, &panel);
                ticket(&mut s, &shared, third + Duration::from_millis(2), Some(OUTPUT))
                    .expect("next agreeing observation restores authority")
            };
            assert_eq!((write.panel.raw, write.percent, write.desired), (50, 12, 12));
        }
    }

    #[test]
    fn w52_ambient_explicit_session_two_samples_and_real_readback() {
        let (shared, t0, panel) = fixture();
        let (ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &ticket, now);
        let job = s.next_fast();
        drop(s);
        assert!(ticket.live_with(now, || Some(OUTPUT)));
        let mut host = Fake {
            light: light(&panel),
            writes: 0,
            wrong_readback: false,
        };
        let before = host.light();
        let valid = || ticket.live_with(now, || Some(OUTPUT));
        let (after, error) = execute_adaptive_light(
            &mut host,
            &job,
            &ticket,
            &panel.key,
            ticket.desired,
            before.as_ref(),
            &valid,
            &|| true,
        );
        assert_eq!(host.writes, 1);
        assert!(!error);
        assert_eq!(after.unwrap().raw, 12);
        let mut host = Fake {
            light: light(&panel),
            writes: 0,
            wrong_readback: true,
        };
        let before = host.light();
        let (after, error) = execute_adaptive_light(
            &mut host,
            &job,
            &ticket,
            &panel.key,
            ticket.desired,
            before.as_ref(),
            &valid,
            &|| true,
        );
        assert_eq!(host.writes, 1);
        assert!(error);
        assert_eq!(after.unwrap().raw, 50);
        let mut changed = panel.clone();
        changed.raw = 51;
        let mut host = Fake {
            light: light(&changed),
            writes: 0,
            wrong_readback: false,
        };
        let before = host.light();
        let (_, error) = execute_adaptive_light(
            &mut host,
            &job,
            &ticket,
            &panel.key,
            ticket.desired,
            before.as_ref(),
            &valid,
            &|| true,
        );
        assert!(error && host.writes == 0); // fresh route but unexpected physical raw
    }

    #[test]
    fn w52_ambient_revocation_preserves_audio_and_never_revives_old_write() {
        let (shared, t0, panel) = fixture();
        let (ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &ticket, now);
        s.queued.audio = Some(Request::Levels {
            target: Target::Pulse {
                name: "synthetic".into(),
                index: 1,
            },
            volume: Some(30),
            mute: false,
        });
        let job = s.next_fast();
        assert!(s.running_fast());
        drop(s);
        assert!(ticket.live_with(now, || Some(OUTPUT)));
        assert!(!ticket.live_with(now, || None)); // unknown/HDR/other output veto
        assert!(!ticket.live_with(now, || Some(OUTPUT + 1)));
        assert!(!ticket.live_with(now + Duration::from_secs(1), || Some(OUTPUT)));
        let mut s = shared.0.lock().unwrap();
        s.light_observation_revision += 1;
        drop(s);
        assert!(!ticket.live_with(now, || Some(OUTPUT)));
        let mut s = shared.0.lock().unwrap();
        // The broker may transiently wait and then return the same output:
        // the old per-write fence is irreversible.
        assert!(s.adaptive.foreground(Some(OWNER), None, now));
        assert!(!s.adaptive.foreground(Some(OWNER), Some(OUTPUT), now));
        assert_ne!(s.adaptive.fence, ticket.fence);
        s.revoke_adaptive();
        assert!(s.running_fast() && s.active_fast.audio.is_some());
        drop(s);
        assert!(!ticket.live_with(now, || Some(OUTPUT)));
        let mut host = Fake {
            light: light(&panel),
            writes: 0,
            wrong_readback: false,
        };
        let before = host.light();
        let (_, error) = execute_adaptive_light(
            &mut host,
            &job,
            &ticket,
            &panel.key,
            ticket.desired,
            before.as_ref(),
            &|| ticket.live_with(now, || Some(OUTPUT)),
            &|| true,
        );
        assert!(error && host.writes == 0);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &ticket, now);
        s.queued.audio = job.audio.clone();
        s.revoke_adaptive();
        assert!(
            s.queued.adaptive_light.is_none()
                && s.queued.light.is_none()
                && s.queued.audio.is_some()
        );
        assert!(s.active_fast.audio.is_some());
    }

    #[test]
    fn m26g_stale_and_noop_gestures_preserve_queued_adaptive_write() {
        use crate::bigpicture::system::display_ergonomics::BacklightReadback;
        let (shared, t0, panel) = fixture();
        let (ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        let seen = BacklightReadback {
            key: &panel.key,
            raw: panel.raw,
            percent: 50,
            revision: s.light_observation_revision,
        };
        let route = s.light_route_revision;
        s.invalidate_light_input();
        assert_eq!(s.light_route_revision, route);
        assert!(!s.admit_manual_light_readback(seen, 80), "an old render cannot write the current route");
        assert!(s.adaptive.has_session());

        let seen = BacklightReadback { revision: s.light_observation_revision, ..seen };
        queue(&mut s, &ticket, now);
        assert!(!s.admit_manual_light_readback(seen, 50), "already at this hardware step");
        assert!(s.adaptive.has_session());
        assert!(s.queued.adaptive_light.is_some());
        assert!(s.admit_manual_light_readback(seen, 80));
        assert!(!s.adaptive.has_session());
        assert!(s.queued.adaptive_light.is_none());
        assert_eq!(s.queued.light_seen_raw, Some(panel.raw));
        assert_eq!(s.queued.light, Some((panel.key.clone(), 80)));
    }

    #[test]
    fn m26g_manual_gesture_cannot_replace_in_flight_adaptive_write() {
        use crate::bigpicture::system::display_ergonomics::BacklightReadback;
        let (shared, t0, panel) = fixture();
        let (ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &ticket, now);
        let _job = s.next_fast();
        let seen = BacklightReadback {
            key: &panel.key,
            raw: panel.raw,
            percent: 50,
            revision: s.light_observation_revision,
        };
        assert!(s.active_fast.light.is_some());
        assert!(!s.admit_manual_light_readback(seen, 80));
        assert!(s.adaptive.has_session());
        assert!(s.queued.light.is_none());
        assert_eq!(s.report.light.as_ref().unwrap().raw, panel.raw);
    }

    #[test]
    fn w52_ambient_changed_source_panel_and_owner_require_new_permission() {
        let (shared, t0, panel) = fixture();
        let (old, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        let next = now + Duration::from_millis(2100);
        renew(&mut s, now, next);
        let mut replaced = panel.clone();
        replaced.identity = PanelIdentity([(1, 2), (1, 9), (1, 4), (1, 5)]);
        sample(&mut s, next, SOURCE, 0.0, &replaced);
        assert!(
            ticket(
                &mut s,
                &shared,
                next + Duration::from_millis(2),
                Some(OUTPUT)
            )
            .is_none()
        );
        assert!(!s.adaptive.has_session());
        assert!(s.adaptive.foreground(
            Some((OWNER.0, OWNER.1 + 1, OWNER.2, OWNER.3)),
            Some(OUTPUT),
            next
        ));
        assert!(!s.adaptive.has_session());
        assert!(!s.adaptive.owner_live(OWNER, next));
        drop(s);
        assert!(!old.live_with(next, || Some(OUTPUT)));
    }

    #[test]
    fn w52_ambient_stability_deadband_source_retirement_and_read_permit() {
        let (shared, t0, mut panel) = fixture();
        let mut s = shared.0.lock().unwrap();
        // Set the observed level near the stable zero-lux suggestion (12).
        panel.raw = 14;
        s.report.light = Some(light(&panel));
        s.light_observation_revision += 1;
        s.adaptive.probe.as_mut().unwrap().panel = panel.clone();
        let start = t0 + Duration::from_millis(2);
        assert!(admit(&mut s, start, Some(OUTPUT)));
        let a = start + Duration::from_millis(10);
        renew(&mut s, t0, a);
        sample(&mut s, a, SOURCE, 0.0, &panel);
        assert!(ticket(&mut s, &shared, a + Duration::from_millis(2), Some(OUTPUT)).is_none());
        let b = a + Duration::from_secs(2);
        renew(&mut s, a, b);
        sample(&mut s, b, SOURCE, 0.0, &panel);
        assert!(ticket(&mut s, &shared, b + Duration::from_millis(2), Some(OUTPUT)).is_none());
        assert!(s.adaptive.has_session());
        let next = b + Duration::from_secs(2);
        renew(&mut s, b, next);
        let replacement = ambient_light::Source {
            directory: (2, 3),
            attribute: (2, 5),
            calibration: None,
        };
        sample(&mut s, next, replacement, 0.0, &panel);
        assert!(
            ticket(
                &mut s,
                &shared,
                next + Duration::from_millis(2),
                Some(OUTPUT)
            )
            .is_none()
        );
        assert!(!s.adaptive.has_session());
        let later = next + Duration::from_secs(2);
        renew(&mut s, next, later);
        let id = s.ambient.request(later).unwrap();
        let permit = ReadPermit {
            owner: OWNER,
            ticket: id,
            shared: Arc::downgrade(&shared),
        };
        assert!(s.adaptive.owner_live(OWNER, later));
        // No real worker or IIO read: a retired actual ticket cannot accept
        // the old sample even if the owner returns.
        s.retire_ambient();
        assert!(!s.ambient.pending_matches(id));
        drop(s);
        assert!(!permit.live());
    }

    #[test]
    fn m28c_adaptive_preference_stays_distinct_from_measured_backlight_across_sensor_recovery() {
        let (shared, t0, panel) = fixture();
        let (old_ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        // Auto suggestion is 12%, but measured backlight remains the actual
        // hardware readback (50%) until a confirmed write lands.
        assert_eq!(old_ticket.percent, 12);
        assert_eq!(s.cached_at(now).brightness_percent, Some(50));
        assert!(s.adaptive.view(&s, OWNER, Some(OUTPUT), now).on);

        // Sensor drops out: session revokes, measured backlight does not jump.
        let drop_at = now + Duration::from_secs(2);
        renew(&mut s, now, drop_at);
        let drop_id = s.ambient.request(drop_at).unwrap();
        s.ambient.complete(drop_id, drop_at, drop_at, Err(AmbientIssue::ServiceNotReady));
        s.revoke_adaptive();
        assert!(!s.adaptive.view(&s, OWNER, Some(OUTPUT), drop_at).on);
        assert_eq!(s.cached_at(drop_at).brightness_percent, Some(50));

        // Sensor recovers after backoff: first sample is observed but unstable,
        // measured backlight remains 50%, and old ticket stays dead.
        let recover_at = drop_at + Duration::from_secs(30);
        renew(&mut s, drop_at, recover_at);
        sample(&mut s, recover_at, SOURCE, 500.0, &panel);
        let view = s.adaptive.view(&s, OWNER, Some(OUTPUT), recover_at + Duration::from_millis(2));
        assert!(!view.on && view.enabled);
        assert_eq!(s.cached_at(recover_at).brightness_percent, Some(50));
        assert!(ticket(&mut s, &shared, recover_at + Duration::from_millis(2), Some(OUTPUT)).is_none());
        drop(s);
        assert!(!old_ticket.live_with(recover_at, || Some(OUTPUT)));
    }

    #[test]
    fn m28y_sleep_wake_manual_override_and_odin3_bounds_block_stale_adaptive_writes() {
        use crate::bigpicture::system::display_ergonomics::{
            BacklightReadback, safe_min_visible_floor,
        };

        // 1. Manual adjustment revokes adaptive mode and blocks stale pre-manual
        // samples from overwriting the current manual brightness setting.
        let (shared, t0, panel) = fixture();
        let (pre_manual_ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &pre_manual_ticket, now);
        let seen = BacklightReadback {
            key: &panel.key,
            raw: panel.raw,
            percent: 50,
            revision: s.light_observation_revision,
        };
        assert!(s.admit_manual_light_readback(seen, 80));
        assert!(!s.adaptive.has_session());
        assert!(s.queued.adaptive_light.is_none());
        let mut manual_panel = panel.clone();
        manual_panel.raw = 80;
        let _manual_job = s.next_fast();
        s.active_fast = Job::default();
        s.publish_light(Some(light(&manual_panel)));
        assert_eq!(s.cached_at(now).brightness_percent, Some(80));

        // A stale ambient sample carrying the pre-manual panel raw (50) cannot
        // overwrite 80% or re-enable adaptive mode until fresh panel readback agrees.
        let after_manual = now + Duration::from_secs(2);
        renew(&mut s, now, after_manual);
        sample(&mut s, after_manual, SOURCE, 0.0, &panel);
        let check_at = after_manual + Duration::from_millis(2);
        assert!(ticket(&mut s, &shared, check_at, Some(OUTPUT)).is_none());
        assert!(!s.adaptive.has_session());
        let view = s.adaptive.view(&s, OWNER, Some(OUTPUT), check_at);
        assert!(!view.on && !view.enabled && !view.panel_proven);
        assert_eq!(s.cached_at(check_at).brightness_percent, Some(80));
        drop(s);
        assert!(!pre_manual_ticket.live_with(check_at, || Some(OUTPUT)));

        // 2. Sleep/wake (wake epoch bump) retires active session, revokes in-flight
        // write tickets and read permits, and never implicitly resumes.
        let (shared, t0, panel) = fixture();
        let (pre_sleep_ticket, now) = stable_ticket(&shared, t0, &panel);
        let mut s = shared.0.lock().unwrap();
        queue(&mut s, &pre_sleep_ticket, now);
        let _job = s.next_fast();
        let read_at = now + Duration::from_secs(2);
        renew(&mut s, now, read_at);
        let read_id = s.ambient.request(read_at).unwrap();
        let permit = ReadPermit {
            owner: OWNER,
            ticket: read_id,
            shared: Arc::downgrade(&shared),
        };
        let wake_owner = (OWNER.0, OWNER.1, OWNER.2, OWNER.3 + 1);
        let wake_at = read_at + Duration::from_millis(10);
        assert!(s.adaptive.foreground(Some(wake_owner), Some(OUTPUT), wake_at));
        assert!(!s.adaptive.has_session());
        assert!(!s.adaptive.owner_live(OWNER, wake_at));
        assert!(s.adaptive.owner_live(wake_owner, wake_at));
        assert!(s.adaptive.probe.is_none());
        drop(s);
        assert!(!permit.live());
        assert!(!pre_sleep_ticket.live_with(wake_at, || Some(OUTPUT)));

        // 3. Real Odin 3 system bounds: dark lux stays at/above anti-blackout floor,
        // bright lux clamps cleanly to ODIN3_MAX_BRIGHTNESS without redundant writes.
        let shared = Shared::default();
        let t0 = Instant::now();
        let mut odin_panel = Panel {
            key: Backlight {
                path: PathBuf::from("synthetic-odin3-dsi"),
                max: ODIN3_MAX_BRIGHTNESS,
            },
            raw: 2000,
            identity: PanelIdentity([(1, 2), (1, 3), (1, 4), (1, 5)]),
            native: None,
        };
        let mut s = shared.0.lock().unwrap();
        s.report.light = Some(light(&odin_panel));
        s.light_observation_revision = 1;
        s.light_route_revision = 2;
        assert!(s.adaptive.foreground(Some(OWNER), Some(OUTPUT), t0));
        sample(&mut s, t0, SOURCE, 120.0, &odin_panel);
        let start = t0 + Duration::from_millis(2);
        assert!(admit(&mut s, start, Some(OUTPUT)));

        let d1 = start + Duration::from_millis(10);
        renew(&mut s, t0, d1);
        sample(&mut s, d1, SOURCE, 0.0, &odin_panel);
        assert!(ticket(&mut s, &shared, d1 + Duration::from_millis(2), Some(OUTPUT)).is_none());
        let d2 = d1 + Duration::from_secs(2);
        renew(&mut s, d1, d2);
        sample(&mut s, d2, SOURCE, 0.0, &odin_panel);
        let dark = ticket(&mut s, &shared, d2 + Duration::from_millis(2), Some(OUTPUT)).unwrap();
        let floor = safe_min_visible_floor(ODIN3_MAX_BRIGHTNESS);
        assert_eq!(dark.percent, 12);
        assert!(dark.desired >= floor && dark.desired <= ODIN3_MAX_BRIGHTNESS);

        let b1 = d2 + Duration::from_secs(2);
        renew(&mut s, d2, b1);
        sample(&mut s, b1, SOURCE, 100_000.0, &odin_panel);
        assert!(ticket(&mut s, &shared, b1 + Duration::from_millis(2), Some(OUTPUT)).is_none());
        let b2 = b1 + Duration::from_secs(2);
        renew(&mut s, b1, b2);
        sample(&mut s, b2, SOURCE, 100_000.0, &odin_panel);
        let bright = ticket(&mut s, &shared, b2 + Duration::from_millis(2), Some(OUTPUT)).unwrap();
        assert_eq!(bright.percent, 100);
        assert_eq!(bright.desired, ODIN3_MAX_BRIGHTNESS);

        // Already at physical ceiling: another bright sample emits no redundant write.
        odin_panel.raw = ODIN3_MAX_BRIGHTNESS;
        s.publish_light(Some(light(&odin_panel)));
        let b3 = b2 + Duration::from_secs(2);
        renew(&mut s, b2, b3);
        sample(&mut s, b3, SOURCE, 100_000.0, &odin_panel);
        assert!(ticket(&mut s, &shared, b3 + Duration::from_millis(2), Some(OUTPUT)).is_none());
    }

    // Offline shared bus. A hook in the actual pinned writer chooses the completion
    // order without sleeps: slow before write, between write and readback, or last.
    struct SplitHost<'a> {
        panel: Panel,
        raw: std::rc::Rc<std::cell::Cell<u32>>,
        audio: Audio,
        lux: Result<ambient_light::Sample, AmbientIssue>,
        auto: usize,
        manual: usize,
        volume_writes: usize,
        before_write: Option<Box<dyn FnOnce() + 'a>>,
        after_write: Option<Box<dyn FnOnce() + 'a>>,
    }
    impl<'a> SplitHost<'a> {
        fn new(panel: Panel, raw: std::rc::Rc<std::cell::Cell<u32>>) -> Self {
            let output = Output { target: Target::Pulse { name: "synthetic-speaker".into(), index: 1 },
                label: "Synthetic".into() };
            Self { panel, raw, audio: Audio { current: output.clone(), outputs: vec![output],
                volume: 50, muted: false }, lux: Ok(ambient_light::Sample { source: SOURCE, lux: 0.0 }),
                auto: 0, manual: 0, volume_writes: 0, before_write: None, after_write: None }
        }
    }
    impl Backend for SplitHost<'_> {
        fn audio(&mut self) -> Option<Audio> { Some(self.audio.clone()) }
        fn set_volume(&mut self, t: &Target, value: u8) -> bool {
            assert_eq!(t, &self.audio.current.target);
            self.audio.volume = value.into();
            self.volume_writes += 1;
            true
        }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool { panic!("unrequested mute") }
        fn select(&mut self, _: &Target) -> bool { panic!("unrequested route change") }
        fn light(&mut self) -> Option<Light> {
            Some(Light { raw: self.raw.get(), ..light(&self.panel) })
        }
        fn ambient_lux(&mut self, valid: &dyn Fn() -> bool) -> Result<ambient_light::Sample, AmbientIssue> {
            assert!(valid(), "real read permit");
            self.lux
        }
        fn adaptive_panel(&mut self) -> Option<Panel> {
            Some(Panel { raw: self.raw.get(), ..self.panel.clone() })
        }
        fn set_light(&mut self, key: &Backlight, raw: u32) -> bool {
            assert_eq!(key, &self.panel.key);
            self.manual += 1;
            self.raw.set(raw);
            true
        }
        fn set_adaptive_light(&mut self, t: &WriteTicket, valid: &dyn Fn() -> bool) -> bool {
            if let Some(f) = self.before_write.take() { f(); }
            if !valid() { return false; }
            self.auto += 1;
            self.raw.set(t.desired);
            if let Some(f) = self.after_write.take() { f(); }
            true
        }
        fn telemetry(&mut self) -> Health { Health::default() }
    }

    fn split_queued() -> (Shared, WriteTicket, Panel) {
        // Backdate only the two fixture observations. Both actual workers and
        // their freshness windows use the real monotonic clock.
        let (shared, t0, p) = fixture_at(Instant::now() - Duration::from_millis(4600));
        let (t, stable) = stable_ticket(&shared, t0, &p);
        let mut s = shared.0.lock().unwrap();
        let now = Instant::now();
        renew(&mut s, stable, now);
        queue(&mut s, &t, now);
        s.queued.audio = Some(Request::Levels {
            target: Target::Pulse { name: "synthetic-speaker".into(), index: 1 },
            volume: Some(30), mute: false,
        });
        let id = s.ambient.request(now).expect("next observation is due");
        s.queued.read_ambient = Some(id);
        s.queued.ambient_permit = Some(ReadPermit { owner: OWNER, ticket: id, shared: Arc::downgrade(&shared) });
        drop(s);
        (shared, t, p)
    }

    fn split_jobs() -> (Shared, WriteTicket, Panel, Job, (Job, u64, u64)) {
        let (shared, t, p) = split_queued();
        let mut s = shared.0.lock().unwrap();
        let fast = s.next_fast();
        let slow = s.next_slow();
        assert!(fast.light.is_some() && fast.audio.is_some() && slow.0.read_ambient.is_some());
        drop(s);
        (shared, t, p, fast, slow)
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Edge { BeforeWrite, BeforeReadback, FastFirst }
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Evidence { Healthy, NoSensor, Late, OtherSource, OtherPanel }

    fn split_case(edge: Edge, evidence: Evidence) {
        let (shared, t, p, fast, (slow, ag, lg)) = split_jobs();
        let raw = std::rc::Rc::new(std::cell::Cell::new(p.raw));
        let mut sensor = SplitHost::new(p.clone(), raw.clone());
        let mut host = SplitHost::new(p.clone(), raw.clone());
        if evidence == Evidence::NoSensor { sensor.lux = Err(AmbientIssue::NoSensor); }
        if evidence == Evidence::OtherSource {
            sensor.lux = Ok(ambient_light::Sample { source: ambient_light::Source {
                attribute: (9, 4), ..SOURCE }, lux: 0.0 });
        }
        if evidence == Evidence::OtherPanel { sensor.panel.identity.0[1] = (8, 9); }
        // In the fast-first order even the panel sample may have been captured
        // before the write: its late delivery must not replace the new raw level.
        let captured = (edge == Edge::FastFirst).then(|| execute(&mut sensor, &slow, || true));
        let mut deliver = Some(Box::new(|| {
            let mut report = captured.unwrap_or_else(|| execute(&mut sensor, &slow, || true));
            if evidence == Evidence::Late {
                report.ambient.as_mut().unwrap().1 -= ambient_light::PROBE_BUDGET;
            }
            let mut s = shared.0.lock().unwrap();
            s.complete_slow(report, ag, lg);
            if evidence == Evidence::Healthy && edge != Edge::FastFirst {
                assert!(s.held_ambient.is_some());
                assert_eq!(s.ambient.adaptive_sample(Instant::now()).unwrap().1.sampled_at, t.sampled);
            } else {
                assert!(s.held_ambient.is_none());
            }
        }) as Box<dyn FnOnce() + '_>);
        match edge {
            Edge::BeforeWrite => host.before_write = deliver.take(),
            Edge::BeforeReadback => host.after_write = deliver.take(),
            Edge::FastFirst => {}
        }
        let report = execute_with_proofs(&mut host, &fast, || true, adjust_audio,
            |ticket| ticket.live_with(Instant::now(), || Some(OUTPUT)));
        let expected_writes = usize::from(evidence == Evidence::Healthy || edge != Edge::BeforeWrite);
        assert_eq!((host.auto, host.manual, host.volume_writes), (expected_writes, 0, 1));
        assert_eq!(report.light.as_ref().unwrap().raw, raw.get());
        assert_eq!(report.light_error, evidence != Evidence::Healthy && edge != Edge::FastFirst);
        shared.0.lock().unwrap().complete_fast(report);
        if let Some(f) = deliver { f(); }
        let mut s = shared.0.lock().unwrap();
        let now = Instant::now();
        let view = s.adaptive.view(&s, OWNER, Some(OUTPUT), now);
        assert_eq!(view.on, evidence == Evidence::Healthy, "{edge:?} {evidence:?}");
        assert!(!view.pending && !s.report.audio_error);
        assert_eq!(s.report.audio.as_ref().unwrap().volume, 30);
        assert_eq!(s.report.light.as_ref().unwrap().raw, if expected_writes == 1 { t.desired } else { p.raw });
        if evidence == Evidence::Healthy {
            assert!(!view.unconfirmed && !s.report.light_error);
            assert!(s.held_ambient.is_none());
            assert!(s.ambient.adaptive_sample(now).unwrap().1.sampled_at > t.sampled);
            assert!(ticket(&mut s, &shared, now, Some(OUTPUT)).is_none(), "no duplicate write");
        }
    }

    #[test]
    fn w53_adaptive_external_raw_override_revokes_session_across_full_readback() {
        for (case, expected_raw, writes, revoked) in [
            ("external-before", 80, 0, true),
            ("external-after", 80, 1, true),
            ("unchanged-failure", 50, 1, false),
            ("confirmed", 12, 1, false),
        ] {
            let (shared, t, p, fast, (slow, ag, lg)) = split_jobs();
            let raw = std::rc::Rc::new(std::cell::Cell::new(p.raw));
            let mut sensor = SplitHost::new(p.clone(), raw.clone());
            let mut host = SplitHost::new(p.clone(), raw.clone());

            // Deliver the genuinely permitted slow sample while the fast
            // ticket is in flight. This must not outlive an external override.
            let report = execute(&mut sensor, &slow, || true);
            shared.0.lock().unwrap().complete_slow(report, ag, lg);
            assert!(shared.0.lock().unwrap().held_ambient.is_some());

            match case {
                "external-before" => raw.set(80),
                "external-after" | "unchanged-failure" => {
                    let external = raw.clone();
                    host.after_write = Some(Box::new(move || external.set(expected_raw)));
                }
                _ => {}
            }
            let report = execute_with_proofs(&mut host, &fast, || true, adjust_audio,
                |ticket| ticket.live_with(Instant::now(), || Some(OUTPUT)));
            assert_eq!((host.auto, host.manual, host.volume_writes), (writes, 0, 1));
            assert_eq!(report.light.as_ref().unwrap().raw, expected_raw);
            assert_eq!(report.light_error, case != "confirmed");

            let mut s = shared.0.lock().unwrap();
            s.complete_fast(report);
            let now = Instant::now();
            let view = s.adaptive.view(&s, OWNER, Some(OUTPUT), now);
            assert_eq!(view.on, !revoked, "{case}");
            assert_eq!(view.unconfirmed, case == "unchanged-failure", "{case}");
            assert!(s.held_ambient.is_none());
            assert!(s.queued.adaptive_light.is_none());
            assert!(!s.report.audio_error && s.report.audio.as_ref().unwrap().volume == 30);
            assert_eq!(s.report.light.as_ref().unwrap().raw, expected_raw);
            if !revoked { continue; }
            assert!(!t.still_owned(&s, now));
            assert!(s.adaptive.probe.is_none());

            // The original held read was invalidated; request an actual next
            // slow sample at its natural immediate due time on the same panel,
            // now with the externally observed brightness.
            let id = s.ambient.request(now).expect("retired held sample cannot hold scheduler");
            s.queued.read_ambient = Some(id);
            s.queued.ambient_permit = Some(ReadPermit { owner: OWNER, ticket: id, shared: Arc::downgrade(&shared) });
            let (slow, ag, lg) = s.next_slow();
            drop(s);
            let latest = execute(&mut sensor, &slow, || true);
            assert!(latest.ambient.as_ref().unwrap().2.is_ok());
            assert_eq!(latest.adaptive_panel.as_ref().unwrap().raw, 80);
            let mut s = shared.0.lock().unwrap();
            s.complete_slow(latest, ag, lg);
            let now = Instant::now();
            assert!(!s.adaptive.has_session());
            assert!(ticket(&mut s, &shared, now, Some(OUTPUT)).is_none());
            // Even newly stable low light cannot silently opt-in again.
            let mut physical = p.clone(); physical.raw = 80;
            let later = now + Duration::from_secs(2) + Duration::from_millis(20);
            renew(&mut s, now, later);
            sample(&mut s, later, SOURCE, 0.0, &physical);
            assert!(ticket(&mut s, &shared, later + Duration::from_millis(2), Some(OUTPUT)).is_none());
            assert_eq!(s.report.light.as_ref().unwrap().raw, 80);
            assert_eq!(raw.get(), 80);
        }
    }

    #[test]
    fn m30m_lux_active_write_orders_healthy_slow_and_fast_receipts() {
        for edge in [Edge::BeforeWrite, Edge::BeforeReadback, Edge::FastFirst] {
            split_case(edge, Evidence::Healthy);
        }
    }

    #[test]
    fn m30m_lux_active_write_loss_stale_or_replacement_revokes_but_keeps_audio() {
        for edge in [Edge::BeforeWrite, Edge::BeforeReadback, Edge::FastFirst] {
            for evidence in [Evidence::NoSensor, Evidence::Late, Evidence::OtherSource, Evidence::OtherPanel] {
                split_case(edge, evidence);
            }
        }
    }

    #[test]
    fn m30m_lux_accepted_manual_rejects_late_ambient_and_preserves_raw_readback() {
        use crate::bigpicture::system::display_ergonomics::BacklightReadback;
        let (shared, old, p) = split_queued();
        let (slow, ag, lg) = shared.0.lock().unwrap().next_slow();
        let raw = std::rc::Rc::new(std::cell::Cell::new(p.raw));
        let mut host = SplitHost::new(p.clone(), raw.clone());
        let stale = execute(&mut host, &slow, || true); // real capture before accepted manual input
        let mut s = shared.0.lock().unwrap();
        let seen = BacklightReadback { key: &p.key, raw: p.raw, percent: 50,
            revision: s.light_observation_revision };
        assert!(s.admit_manual_light_readback(seen, 80));
        s.complete_slow(stale, ag, lg);
        assert!(!s.adaptive.has_session() && s.adaptive.probe.is_none());
        assert!(s.queued.adaptive_light.is_none() && s.queued.audio.is_some());
        let fast = s.next_fast();
        drop(s);
        assert!(!old.live_with(Instant::now(), || Some(OUTPUT)));
        let report = execute(&mut host, &fast, || true);
        assert!(!report.light_error && !report.audio_error);
        shared.0.lock().unwrap().complete_fast(report);
        assert_eq!((host.auto, host.manual, host.volume_writes, raw.get()), (0, 1, 1, 80));
        assert_eq!(shared.0.lock().unwrap().report.light.as_ref().unwrap().raw, 80);
    }


    #[test]
    fn m54j_manual_readback_is_a_barrier_to_rearming_adaptive_brightness() {
        // The Display settings row and Quick Access adaptive toggle share
        // this admission path. Use independent clocks and a synthetic panel;
        // no timing sleeps or hardware writes are allowed in this regression.
        for (manual_percent, extreme, resume_lux, auto_percent) in [
            (80, 0.0, 0.0, 12),
            (30, 100_000.0, 100_000.0, 100),
        ] {
            let (shared, t0, mut p) =
                fixture_at(Instant::now() - Duration::from_millis(4600));
            {
                let mut s = shared.0.lock().unwrap();
                p.key.max = ODIN3_MAX_BRIGHTNESS;
                p.raw = p.key.raw_target(50);
                s.publish_light(Some(light(&p)));
                // The replacement route must supply a current probe.
                s.ambient.invalidate();
                sample(&mut s, t0, SOURCE, 0.0, &p);
            }
            let mut s = shared.0.lock().unwrap();
            let begin = t0 + Duration::from_millis(2);
            assert!(admit(&mut s, begin, Some(OUTPUT)));
            let a = begin + Duration::from_millis(10);
            renew(&mut s, t0, a);
            sample(&mut s, a, SOURCE, 0.0, &p);
            let b = a + Duration::from_secs(2);
            renew(&mut s, a, b);
            sample(&mut s, b, SOURCE, 0.0, &p);
            let before = b + Duration::from_millis(2);
            let old = ticket(&mut s, &shared, before, Some(OUTPUT)).expect("initial auto write");
            queue(&mut s, &old, before);

            let old_raw = p.raw;
            let rendered = super::super::super::display_ergonomics::BacklightReadback {
                key: &p.key, raw: old_raw, percent: light(&p).percent(),
                revision: s.light_observation_revision,
            };
            assert!(s.admit_manual_light_readback(rendered, manual_percent));
            assert!(!s.adaptive.has_session() && s.queued.adaptive_light.is_none());
            let manual = s.next_fast();
            assert_eq!(manual.light, Some((p.key.clone(), manual_percent)));
            assert_eq!(manual.light_seen_raw, Some(old_raw));

            // The ALS result was captured while the fast manual write still
            // had no readback. It may inform the off-state cache, but must
            // not establish the panel proof used by either opt-in control.
            let during = b + Duration::from_secs(2);
            renew(&mut s, before, during);
            let id = s.ambient.request(during).unwrap();
            s.publish_ambient(AmbientReceipt {
                id, at: during, received: during + Duration::from_millis(1),
                sample: Ok(ambient_light::Sample { source: SOURCE, lux: extreme }),
                panel: Some(p.clone()),
            });
            let check = during + Duration::from_millis(2);
            assert!(s.ambient.adaptive_sample(check).is_some(), "delayed probe reached the cache");
            assert!(s.adaptive.probe.is_none(), "no panel proof while manual readback is pending");
            assert!(!s.adaptive.view(&s, OWNER, Some(OUTPUT), check).enabled);
            assert!(!admit(&mut s, check, Some(OUTPUT)));
            assert_eq!(s.report.light.as_ref().unwrap().raw, old_raw);

            // Readback completion comes from this precise manual operation.
            // A later observation carrying the old raw still cannot re-arm.
            p.raw = p.key.raw_target(manual_percent);
            s.complete_fast(Report { light: Some(light(&p)), ..Report::default() });
            assert_eq!(s.report.light.as_ref().unwrap().raw, p.raw);
            assert!(!old.still_owned(&s, check));
            let late = during + Duration::from_secs(2);
            renew(&mut s, during, late);
            sample(&mut s, late, SOURCE, extreme, &Panel { raw: old_raw, ..p.clone() });
            let check = late + Duration::from_millis(2);
            assert!(!s.adaptive.view(&s, OWNER, Some(OUTPUT), check).enabled);
            assert!(!admit(&mut s, check, Some(OUTPUT)));
            assert!(ticket(&mut s, &shared, check, Some(OUTPUT)).is_none());

            // A non-finite sensor result cannot invent a bright or dim target.
            let invalid = late + Duration::from_secs(2);
            renew(&mut s, late, invalid);
            let id = s.ambient.request(invalid).unwrap();
            s.ambient.complete(id, invalid, invalid, Ok(ambient_light::Sample {
                source: SOURCE, lux: f64::NAN,
            }));
            assert!(s.ambient.adaptive_sample(invalid).is_none());
            assert!(!admit(&mut s, invalid, Some(OUTPUT)));
            assert_eq!(s.report.light.as_ref().unwrap().raw, p.raw);

            let ready = invalid + Duration::from_secs(30);
            renew(&mut s, invalid, ready);
            sample(&mut s, ready, SOURCE, resume_lux, &p);
            let start = ready + Duration::from_millis(2);
            let off = s.adaptive.view(&s, OWNER, Some(OUTPUT), start);
            assert!(!off.on && off.enabled);
            assert!(admit(&mut s, start, Some(OUTPUT)));
            assert_ne!(s.adaptive.mode_token(), off.mode_token);
            assert!(s.ambient.adaptive_sample(start).is_none(), "burn pre-opt-in data");

            // Covered/flash outlier after opt-in followed by a different
            // observation cannot complete the two agreeing-sample proof.
            let first = start + Duration::from_millis(10);
            renew(&mut s, start, first);
            let outlier = if auto_percent == 12 { 100_000.0 } else { 0.0 };
            sample(&mut s, first, SOURCE, outlier, &p);
            assert!(ticket(&mut s, &shared, first + Duration::from_millis(2), Some(OUTPUT)).is_none());
            let second = first + Duration::from_secs(2);
            renew(&mut s, first, second);
            sample(&mut s, second, SOURCE, resume_lux, &p);
            assert!(ticket(&mut s, &shared, second + Duration::from_millis(2), Some(OUTPUT)).is_none());
            let third = second + Duration::from_secs(2);
            renew(&mut s, second, third);
            sample(&mut s, third, SOURCE, resume_lux, &p);
            let confirmed = ticket(&mut s, &shared, third + Duration::from_millis(2), Some(OUTPUT))
                .expect("two fresh agreeing results restore automatic operation");
            assert_eq!((confirmed.panel.raw, confirmed.percent), (p.raw, auto_percent));
            assert_eq!(confirmed.desired, p.key.raw_target(auto_percent));
            assert!((p.key.curve().min_visible()..=ODIN3_MAX_BRIGHTNESS).contains(&confirmed.desired));
            assert_eq!(s.report.light.as_ref().unwrap().raw, p.raw, "ticket is not readback");
        }
    }

    #[test]
    fn m56t_delayed_probe_recovery_rearms_only_explicit_fresh_pair_and_manual_wins() {
        use crate::bigpicture::system::display_ergonomics::BacklightReadback;
        // Delayed bright receipt arrives at the exact worker budget.
        // Never publish its 100% advice, even after an old stable dark ticket.
        for delay in [ambient_light::PROBE_BUDGET, ambient_light::PROBE_BUDGET+Duration::from_millis(1)] {
            let (shared,t0,panel)=fixture_at(Instant::now()-Duration::from_secs(5));
            let (old,now)=stable_ticket(&shared,t0,&panel);
            let mut s=shared.0.lock().unwrap();
            queue(&mut s,&old,now);
            assert!(old.still_owned(&s,now));
            let at=now+Duration::from_secs(2);
            renew(&mut s,now,at);
            let id=s.ambient.request(at).unwrap();
            let received=at+delay;
            s.publish_ambient(AmbientReceipt{
                id,at,received,sample:Ok(ambient_light::Sample{source:SOURCE,lux:10_000.0}),
                panel:Some(panel.clone()),
            });
            assert_eq!(s.ambient.view(received),AmbientLightView::Unavailable(AmbientIssue::Stale));
            assert!(!s.adaptive.has_session()&&s.adaptive.probe.is_none());
            assert!(s.queued.light.is_none()&&s.queued.adaptive_light.is_none());
            assert!(!old.still_owned(&s,received));
            assert_eq!(s.report.light.as_ref().unwrap().raw,50);
            let retry=received+Duration::from_secs(30);
            assert!(s.ambient.request(retry-Duration::from_millis(1)).is_none());
            renew(&mut s,at,retry);
            let fresh=s.ambient.request(retry).unwrap();
            s.ambient.complete(id,at,received,Ok(ambient_light::Sample{source:SOURCE,lux:0.0}));
            assert!(s.ambient.pending_matches(fresh));
            // A nonnumeric new result cannot revive the previous generation.
            s.ambient.complete(fresh,retry,retry,Ok(ambient_light::Sample{source:SOURCE,lux:f64::INFINITY}));
            assert_eq!(s.ambient.view(retry),AmbientLightView::Unavailable(AmbientIssue::ReadFailed));
            let recovered=retry+Duration::from_secs(30);
            renew(&mut s,retry,recovered);
            sample(&mut s,recovered,SOURCE,10_000.0,&panel);
            let off=s.adaptive.view(&s,OWNER,Some(OUTPUT),recovered);
            assert!(!off.on&&off.enabled);
            assert!(ticket(&mut s,&shared,recovered,Some(OUTPUT)).is_none());
            // A renewed reading is not implicit opt-in. A fresh explicit
            // consent starts a separate session and burns the old cache.
            let begin=recovered+Duration::from_millis(2);
            assert!(admit(&mut s,begin,Some(OUTPUT)));
            assert_ne!(s.adaptive.mode_token(),off.mode_token);
            assert!(s.ambient.adaptive_sample(begin).is_none());
            let first=begin+Duration::from_millis(10);
            let mut latest=None;
            let mut last=begin;
            for (i,lux) in [0.0,10_000.0,0.0,10_000.0,10_000.0].into_iter().enumerate(){
                let sampled=first+Duration::from_secs(2*i as u64);
                renew(&mut s,last,sampled);
                sample(&mut s,sampled,SOURCE,lux,&panel);
                let tick=ticket(&mut s,&shared,sampled+Duration::from_millis(2),Some(OUTPUT));
                if i<4 {assert!(tick.is_none(),"alternating dark/bright must not grant a write");}
                else {latest=tick;}
                last=sampled;
            }
            let new=latest.expect("fresh agreeing bright pair must recover following");
            assert_eq!((new.panel.raw,new.percent,new.desired),(50,100,100));
            assert_ne!(new.session,old.session);
            queue(&mut s,&new,last+Duration::from_millis(2));
            let seen=BacklightReadback{key:&panel.key,raw:50,percent:50,revision:s.light_observation_revision};
            assert!(s.admit_manual_light_readback(seen,30));
            assert!(!s.adaptive.has_session()&&s.queued.adaptive_light.is_none());
            assert_eq!(s.queued.light,Some((panel.key.clone(),30)));
            assert_eq!(s.report.light.as_ref().unwrap().raw,50,"pending manual is not a measured write");
            assert!(!new.still_owned(&s,last+Duration::from_millis(2)));
            let later=last+Duration::from_secs(2);
            renew(&mut s,last,later);
            sample(&mut s,later,SOURCE,10_000.0,&panel);
            assert!(ticket(&mut s,&shared,later,Some(OUTPUT)).is_none());
            assert!(!admit(&mut s,later,Some(OUTPUT)),"manual work remains authoritative");
            assert_eq!(s.queued.light,Some((panel.key.clone(),30)));
        }
    }

    #[test]
    fn m30m_lux_held_sample_cannot_renew_expiry_or_survive_off_and_manual() {
        use crate::bigpicture::system::display_ergonomics::BacklightReadback;
        let (shared, t, p, fast, (slow, ag, lg)) = split_jobs();
        let raw = std::rc::Rc::new(std::cell::Cell::new(p.raw));
        let mut sensor = SplitHost::new(p.clone(), raw.clone());
        let report = execute(&mut sensor, &slow, || true);
        let mut s = shared.0.lock().unwrap();
        s.complete_slow(report, ag, lg);
        assert!(s.held_ambient.is_some());
        let now = Instant::now();
        let expired = t.sampled + Duration::from_secs(6);
        renew(&mut s, now, expired);
        assert!(s.adaptive.owner_live(OWNER, expired));
        drop(s);
        assert!(t.live_with(now, || Some(OUTPUT)));
        assert!(!t.live_with(expired, || Some(OUTPUT)), "a fresh, held receipt cannot extend the old timestamp");
        shared.0.lock().unwrap().revoke_adaptive(); // explicit Off at the I/O boundary
        let mut host = SplitHost::new(p.clone(), raw.clone());
        let report = execute_with_proofs(&mut host, &fast, || true, adjust_audio,
            |ticket| ticket.live_with(Instant::now(), || Some(OUTPUT)));
        assert!(report.light_error);
        assert_eq!((host.auto, host.volume_writes, raw.get()), (0, 1, p.raw));
        let mut s = shared.0.lock().unwrap();
        s.complete_fast(report);
        assert!(s.held_ambient.is_none() && s.adaptive.probe.is_none());
        assert!(!s.adaptive.has_session());
        let seen = BacklightReadback { key: &p.key, raw: p.raw, percent: 50,
            revision: s.light_observation_revision };
        assert!(s.admit_manual_light_readback(seen, 80));
        let manual = s.next_fast();
        drop(s);
        assert!(!t.live_with(Instant::now(), || Some(OUTPUT)));
        let report = execute(&mut host, &manual, || true);
        shared.0.lock().unwrap().complete_fast(report);
        assert_eq!((host.auto, host.manual, raw.get()), (0, 1, 80));
        assert_eq!(shared.0.lock().unwrap().report.light.as_ref().unwrap().raw, 80);
    }
}
