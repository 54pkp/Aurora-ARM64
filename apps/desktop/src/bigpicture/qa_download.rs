//! Opt-in painter evidence, never a claim about swap, presentation or physical output.
//! Only the numeric projection is serializable; owner, AppID and raw worker lease are not.
use egui::{Painter, Rect, Shape};
use model::{AppId, DownloadStatus, SteamId};
use serde::Serialize;

#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct Paint {
    // Visible intersection in egui points (not inferred CSS or physical pixels).
    top_base_visible_pt: Option<[f32; 4]>,
    hero_base_visible_pt: Option<[f32; 4]>,
    action_visible_pt: Option<[f32; 4]>,
    graph_visible_net_rects: Option<usize>,
    action_backplates: Option<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct Cursor(egui::LayerId, u64, usize);

impl Cursor {
    pub(super) fn at(p: &Painter) -> Self {
        Self(p.layer_id(), p.ctx().cumulative_pass_nr(),
            p.ctx().graphics(|g| g.get(p.layer_id()).map_or(0, |l| l.next_idx().0)))
    }

    // Read only filled, nontransparent rects in this painter call. Never inspect text,
    // asset handles, job labels or paths. Return None for invisible or invalid regions.
    fn visible_fills(self, p: &Painter, area: Rect, exact: bool) -> Option<(usize, Option<[f32; 4]>)> {
        if self.0 != p.layer_id() || self.1 != p.ctx().cumulative_pass_nr()
            || !area.is_finite() || !area.intersect(p.clip_rect()).is_positive() {
            return None;
        }
        p.ctx().graphics(|g| {
            let list = g.get(p.layer_id())?;
            if self.2 > list.next_idx().0 { return None; }
            let mut count = 0;
            let mut first = None;
            for entry in list.all_entries().skip(self.2) {
                let Shape::Rect(r) = &entry.shape else { continue };
                if r.fill.a() == 0 || !r.rect.is_finite() || (exact && r.rect != area) { continue; }
                let visible = r.rect.intersect(entry.clip_rect).intersect(p.clip_rect()).intersect(area);
                if visible.is_positive() {
                    count += 1;
                    first.get_or_insert([visible.left(), visible.top(), visible.width(), visible.height()]);
                }
            }
            Some((count, first))
        })
    }
}

impl Paint {
    pub(super) fn base(&mut self, start: Cursor, p: &Painter, rect: Rect, hero: bool) {
        let geometry = start.visible_fills(p, rect, true).and_then(|(_, rect)| rect);
        if hero { self.hero_base_visible_pt = geometry; } else { self.top_base_visible_pt = geometry; }
    }
    pub(super) fn graph(&mut self, start: Cursor, p: &Painter, rect: Rect) {
        // The actual graph emits one Rect per visible net bar and LineSegments for disk.
        self.graph_visible_net_rects = start.visible_fills(p, rect, false).map(|(n, _)| n);
    }
    pub(super) fn action(&mut self, start: Cursor, p: &Painter, rect: Rect) {
        if let Some((count, geom)) = start.visible_fills(p, rect, true) {
            self.action_backplates = Some(count);
            self.action_visible_pt = geom;
        }
    }
}

#[derive(Clone, Copy, Serialize)]
struct Transfer {
    downloaded_bytes: u64, download_total_bytes: u64, disk_done_bytes: u64, disk_total_bytes: u64,
    worker_net_bps: u64, worker_disk_bps: u64,
    drawn_net_bps: u64, drawn_disk_bps: u64,
    paused: bool,
}

#[derive(Clone, Copy, Serialize)]
struct Fields {
    queue_len: usize, nonterminal_count: usize, active_count: usize,
    effective_head_present: bool, worker_present: bool, head_matches_worker: Option<bool>,
    remote_clients: Option<usize>, transfer: Option<Transfer>, paint: Paint,
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    fields: Fields,
    // Equality only, never emitted (even hashed). Include owner and dispatch lease, not app alone.
    key: Option<(SteamId, Option<u64>, AppId, u64)>,
}

impl Sample {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(owner: SteamId, worker: Option<(AppId, u64)>, head: Option<AppId>,
        queue_len: usize, nonterminal_count: usize, active_count: usize, remote_clients: Option<usize>,
        status: Option<&DownloadStatus>, drawn_rates: Option<(u64, u64)>, paint: Paint) -> Self {
        let head_matches_worker = head.zip(worker).map(|(head, (worker, _))| head == worker);
        let key = worker.filter(|&(app, job)| owner != 0 && app != 0 && job != 0
            && head_matches_worker == Some(true)).map(|(app, job)| (owner, None, app, job));
        let transfer = status.filter(|s| head == Some(s.app_id) && key.is_some()).zip(drawn_rates)
            .map(|(s, (net, disk))| Transfer {
                downloaded_bytes: s.downloaded, download_total_bytes: s.download_total,
                disk_done_bytes: s.disk_done, disk_total_bytes: s.disk_total,
                worker_net_bps: s.speed, worker_disk_bps: s.disk_speed,
                drawn_net_bps: net, drawn_disk_bps: disk, paused: s.paused,
            });
        Self { fields: Fields { queue_len, nonterminal_count, active_count,
            effective_head_present: head.is_some(), worker_present: worker.is_some(), head_matches_worker,
            remote_clients, transfer, paint }, key }
    }

    /// Called only on the native route. Suppress inherited raw samples until
    /// this exact owner/epoch/App/job was published, preserving the anonymous
    /// JSON shape and separating an observed empty queue from unknown.
    pub(super) fn bound_to_native_frame(
        mut self, frame: Option<&crate::builtin::downloads::NativeQueueFrame>,
    ) -> Self {
        let scope = frame.and_then(|frame| {
            let current = frame.current?;
            let worker = (current.app, current.job);
            // The typed frame itself, not just its embedded app, is the
            // receipt. A stale current sample can survive an identical AppID
            // restart or queue change; do not emit that sample as the new job.
            if current.login_epoch == 0 || frame.worker != Some(worker)
                || frame.upcoming.contains(&current.app)
            { return None; }
            let scope = self.key.filter(|&(owner, _, app, job)|
                (owner, app, job) == (current.owner, current.app, current.job))?;
            if let Some(t) = self.fields.transfer {
                let m = current.metrics;
                use client::download::TransferActivity;
                if (t.downloaded_bytes, t.download_total_bytes, t.disk_done_bytes, t.disk_total_bytes)
                    != (m.network.done, m.network.total.unwrap_or(0), m.disk.done, m.disk.total.unwrap_or(0))
                    || (t.worker_net_bps, t.worker_disk_bps) != (m.network_bps, m.disk_bps)
                    || (t.drawn_net_bps, t.drawn_disk_bps) != (m.network_bps, m.disk_bps)
                    || t.paused != matches!(m.phase, TransferActivity::Paused(_))
                { return None; }
            }
            Some((scope.0, Some(current.login_epoch), scope.2, scope.3))
        });
        self.key = scope;
        if scope.is_none() { self.fields.transfer = None; }
        self
    }
}

#[derive(Default)]
pub(super) struct Continuity {
    seq: u64,
    // visit, page entry time, root pass and private worker equality. A gap starts a NEW segment;
    // repeated app IDs, owners or dispatches cannot revive a hidden/discarded interval.
    last: Option<((u64, u64), u64, (SteamId, Option<u64>, AppId, u64))>,
}

#[derive(Serialize)]
pub(super) struct Evidence {
    #[serde(flatten)]
    fields: Fields,
    worker_seq: Option<u64>,
}

impl Continuity {
    pub(super) fn retained(&mut self, visit: (u64, u64), pass: u64, sample: Sample) -> Evidence {
        let worker_seq = sample.key.and_then(|key| {
            if !self.last.is_some_and(|(v, p, k)| v == visit && p.checked_add(1) == Some(pass) && k == key) {
                self.seq = self.seq.checked_add(1)?;
            }
            Some(self.seq)
        });
        self.last = sample.key.zip(worker_seq).map(|(key, _)| (visit, pass, key));
        Evidence { fields: sample.fields, worker_seq }
    }
}

#[cfg(test)]
mod w122_downloads {
    use super::*;
    use egui::{Color32, CornerRadius, LayerId, Order, Pos2, Stroke, Vec2};
    use crate::bigpicture::steam_skin_views as ssv;

    #[test]
    fn w122_downloads_projection_preserves_nulls_actual_bytes_and_private_lease_rotation() {
        let owner = 978150431; let id = 975310284;
        let make = |who, lease, head, remote| {
            let d = DownloadStatus { app_id: id, paused: true, downloaded: 507, download_total: 813,
                disk_done: 617, disk_total: 914, speed: 17, disk_speed: 23,
                notes: vec!["private-title".into()], install_dir: Some("private-path".into()), ..Default::default() };
            Sample::new(who, lease, head, 4, 2, 0, remote, Some(&d), Some((0,0)), Paint::default())
        };
        let a = Some((id, 15848926)); let b = Some((id, 15848927));
        let v = (1, 2); let mut c = Continuity::default();
        let row = c.retained(v, 1, make(owner, a, Some(id), None));
        let j = serde_json::to_value(&row).unwrap();
        assert_eq!(j["worker_seq"],1); assert_eq!(j["queue_len"],4); assert_eq!(j["active_count"],0);
        assert_eq!(j["nonterminal_count"],2); assert_eq!(j["head_matches_worker"],true);
        assert_eq!(j.get("remote_clients"),Some(&serde_json::Value::Null));
        assert_eq!(j["transfer"],serde_json::json!({"downloaded_bytes":507,"download_total_bytes":813,
            "disk_done_bytes":617,"disk_total_bytes":914,"worker_net_bps":17,"worker_disk_bps":23,
            "drawn_net_bps":0,"drawn_disk_bps":0,"paused":true}));
        for private in ["978150431","975310284","15848926","private-title","private-path"] {
            assert!(!j.to_string().contains(private));
        }
        assert_eq!(c.retained(v,2,make(owner,a,Some(id),Some(0))).worker_seq,Some(1));
        let resumed = c.retained(v,3,make(owner,b,Some(id),Some(0)));
        assert_eq!(resumed.worker_seq,Some(2)); assert_eq!(resumed.fields.remote_clients,Some(0));
        assert_eq!(c.retained(v,4,make(owner+1,b,Some(id),None)).worker_seq,Some(3));
        assert_eq!(c.retained(v,6,make(owner+1,b,Some(id),None)).worker_seq,Some(4)); // hidden pass
        assert_eq!(c.retained((2,2),7,make(owner+1,b,Some(id),None)).worker_seq,Some(5));
        let mismatch = c.retained((2,2),8,make(owner,b,Some(id+1),None));
        assert_eq!(mismatch.fields.head_matches_worker,Some(false));
        assert!(mismatch.fields.transfer.is_none() && mismatch.worker_seq.is_none());
        let empty = c.retained(v,9,Sample::new(owner,None,None,0,0,0,None,None,None,Paint::default()));
        assert!(empty.fields.head_matches_worker.is_none() && empty.fields.transfer.is_none());
        assert!(empty.worker_seq.is_none() && !empty.fields.worker_present && !empty.fields.effective_head_present);
    }

    #[test]
    fn ui_w14_anonymous_continuity_rejects_unobserved_and_rotates_same_owner_epoch() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        let d = DownloadStatus { app_id: 91, phase: model::DownloadPhase::Downloading,
            downloaded: 40, download_total: 80, ..Default::default() };
        let mut frame = NativeQueueFrame { worker: Some((91, 5)), current: Some(NativeTransfer {
            owner: 7, login_epoch: 2, app: 91, job: 5,
            metrics: client::download::transfer_readback(&d, true, None),
            cancellable: true, pausable: true, resumable: false,
        }), upcoming: vec![12, 11], queue_published: true, catalog_ready: true, last_result: None };
        let read = |readback: Option<&NativeQueueFrame>| Sample::new(7, Some((91, 5)), Some(91), 2, 1, 1,
            None, Some(&d), Some((0, 0)), Paint::default()).bound_to_native_frame(readback);
        let mut continuity = Continuity::default();
        let visit = (5, 6);
        assert!(continuity.retained(visit, 1, read(None)).fields.transfer.is_none());
        assert_eq!(continuity.retained(visit, 2, read(Some(&frame))).worker_seq, Some(1));
        frame.current.as_mut().unwrap().login_epoch = 3;
        let fresh = continuity.retained(visit, 3, read(Some(&frame)));
        assert_eq!(fresh.worker_seq, Some(2));
        let json = serde_json::to_value(&fresh).unwrap();
        for private in ["login_epoch", "owner", "app", "job"] { assert!(json.get(private).is_none()); }
        frame.current.as_mut().unwrap().job = 8;
        assert!(continuity.retained(visit, 4, read(Some(&frame))).fields.transfer.is_none());
    }

    #[test]
    fn w52_native_anonymous_resume_rejects_stale_scope_counters_and_drawn_rates() {
        use crate::builtin::downloads::{NativeQueueFrame, NativeTransfer};
        use client::download::{TransferPause, transfer_readback};
        let active = DownloadStatus { app_id: 91, phase: model::DownloadPhase::Downloading,
            downloaded: 40, download_total: 80, disk_done: 10, disk_total: 100,
            speed: 12, disk_speed: 5, ..Default::default() };
        let mut frame = NativeQueueFrame { worker: Some((91, 5)), current: Some(NativeTransfer {
            owner: 7, login_epoch: 2, app: 91, job: 5,
            metrics: transfer_readback(&active, true, None),
            cancellable: true, pausable: true, resumable: false,
        }), upcoming: vec![12, 11], queue_published: true, catalog_ready: true, last_result: None };
        let read = |d: &DownloadStatus, drawn, frame: &NativeQueueFrame| Sample::new(
            7, Some((91, 5)), Some(91), 2, 1, 1, None, Some(d), drawn, Paint::default())
            .bound_to_native_frame(Some(frame));
        assert!(read(&active, Some((12, 5)), &frame).fields.transfer.is_some());
        assert!(read(&active, Some((12, 4)), &frame).fields.transfer.is_none());
        assert!(read(&active, None, &frame).fields.transfer.is_none()); // unknown rate is not zero
        let different_count = DownloadStatus { disk_done: 11, ..active.clone() };
        assert!(read(&different_count, Some((12, 5)), &frame).fields.transfer.is_none());
        frame.worker = Some((91, 6));
        assert!(read(&active, Some((12, 5)), &frame).key.is_none());
        frame.worker = Some((91, 5));
        frame.current.as_mut().unwrap().login_epoch = 0;
        assert!(read(&active, Some((12, 5)), &frame).key.is_none());
        frame.current.as_mut().unwrap().login_epoch = 2;
        frame.upcoming.push(91);
        assert!(read(&active, Some((12, 5)), &frame).key.is_none());
        frame.upcoming.pop();

        frame.current.as_mut().unwrap().metrics = transfer_readback(&active, true, Some(TransferPause::Storage));
        let paused = DownloadStatus { paused: true, speed: 0, disk_speed: 0, ..active.clone() };
        assert!(read(&active, Some((12, 5)), &frame).fields.transfer.is_none());
        assert!(read(&paused, Some((0, 0)), &frame).fields.transfer.is_some());
        assert!(read(&paused, Some((12, 5)), &frame).fields.transfer.is_none());
        frame.current.as_mut().unwrap().metrics = transfer_readback(&active, true, None);
        // After the exact same job resumes, a missing rate window remains
        // unobserved rather than emitting the last pause zero or old speed.
        assert!(read(&active, None, &frame).fields.transfer.is_none());
        assert!(read(&paused, Some((0, 0)), &frame).fields.transfer.is_none());
        assert!(read(&active, Some((12, 5)), &frame).fields.transfer.is_some());
    }

    #[test]
    fn w122_downloads_actual_painters_count_only_their_emitted_visible_rects() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0,240.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            let layer = LayerId::new(Order::Middle, egui::Id::unique("isolated-paint"));
            let p = ctx.layer_painter(layer).with_clip_rect(rect);
            let mut probe = Paint::default();
            // A preceding unrelated rect cannot be counted as this painter's output.
            p.rect_filled(rect,CornerRadius::ZERO,Color32::WHITE);
            let idle = Cursor::at(&p);
            ssv::paint_downloads_idle_top_section(&p,rect,1.0);
            probe.base(idle,&p,rect,false);
            assert_eq!(probe.top_base_visible_pt,Some([0.,0.,1000.,240.]));
            let layout = ssv::layout_downloads_active_top_section(rect,false,false,false,true,1.);
            let start=Cursor::at(&p);
            ssv::paint_downloads_active_graph(&p,&layout,&[0.;4],&[0.;4],1.);
            probe.graph(start,&p,layout.graph_rect);
            assert_eq!(probe.graph_visible_net_rects,Some(0));
            let start=Cursor::at(&p);
            ssv::paint_downloads_active_graph(&p,&layout,&[200.;4],&[50.;4],1.);
            probe.graph(start,&p,layout.graph_rect);
            assert_eq!(probe.graph_visible_net_rects,Some(4)); // disk lines are not net bars
            let clipped=p.with_clip_rect(Rect::from_min_size(rect.max,Vec2::splat(20.)));
            probe.graph(Cursor::at(&clipped),&clipped,layout.graph_rect);
            assert_eq!(probe.graph_visible_net_rects,None);
            let d = ssv::ActiveTopSectionData { net_rate_text:"-".into(),peak_rate_text:"-".into(),
                disk_rate_text:"-".into(),throttle_text:None,net_bar:None,disk_bar:None,
                fallback_status:None,eta_text:None,paused:false };
            let start=Cursor::at(&p);
            ssv::paint_downloads_active_right_column(&p,&layout,&d,false,1.,None);
            probe.action(start,&p,layout.action_btn);
            assert_eq!(probe.action_backplates,Some(1));
            let start = Cursor::at(&p);
            p.line_segment([rect.min,rect.max],Stroke::new(1.,Color32::WHITE));
            probe.action(start,&p,layout.action_btn);
            assert_eq!(probe.action_backplates,Some(0));
            assert!(probe.action_visible_pt.is_none());
        });
        textures.finish(&mut out);
    }
}
