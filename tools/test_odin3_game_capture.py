"""Offline contract assertions. They do not run a compositor or capture pixels."""
from pathlib import Path
import unittest
import json
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
EXP = ROOT / "packaging/odin3/experiments"
XML = EXP / "aurora-game-capture-v1.xml"
PATCH = EXP / "sway-1.12-game-capture.patch"
WLR = EXP / "wlroots-0.20.2-game-capture.patch"
WORKFLOW = ROOT / ".github/workflows/odin3-rotation.yml"


def new_c():
    patch = PATCH.read_text(encoding="utf-8")
    text = patch.split("diff --git a/sway/game_capture.c", 1)[1]
    text = text.split("diff --git", 1)[0]
    return "\n".join(line[1:] for line in text.splitlines() if line.startswith("+") and not line.startswith("+++"))


def new_wlr_c():
    text = WLR.read_text(encoding="utf-8").split("diff --git a/render/vulkan/game_capture.c", 1)[1]
    return "\n".join(line[1:] for line in text.splitlines() if line.startswith("+") and not line.startswith("+++"))


class PrivateJobModel:
    """Synthetic reference for exact identity/commit and GPU/credit lifetime.
    No renderer, device, screen or capture input is used by this fixture.
    """
    def __init__(self):
        self.current = None
        self.approved = False
        self.job = None
        self.credit = None
        self.frames = []
        self.delivered_commit = 0
        self.wanted = None
        self.next_seq = 0

    def start(self, token):
        assert self.job is None and self.credit is None
        self.current = token
        self.approved = True

    def commit(self, token, source, buffer=True):
        if not self.approved or self.current is None:
            return False
        if token[:-1] != self.current[:-1]:
            self.revoke()
            return False
        if not buffer:
            self.wanted = None
            return False
        if token[-1] < self.current[-1] or token[-1] <= self.delivered_commit:
            return False
        self.current = token
        if self.job or self.credit is not None:
            if self.job is None or token[-1] > self.job["token"][-1]:
                self.wanted = (token, bytes(source))
            return False
        self.wanted = None
        self.job = dict(token=token, source=bytes(source), submitted=False, cancelled=False, pinned=True)
        return True

    def acquire(self, success):
        if not self.job:
            return False
        if self.job["cancelled"] or not success:
            self.job = None
            return False
        self.job["submitted"] = True
        return True

    def revoke(self):
        self.approved = False
        self.current = None
        self.wanted = None
        self.credit = None
        if self.job:
            self.job["cancelled"] = True
            if not self.job["submitted"]:
                self.job = None

    def complete(self, fence_ok):
        if not self.job:
            return None
        if not fence_ok:  # timeout/unknown completion is not a release
            self.revoke()
            return None
        job, self.job = self.job, None
        if not job["submitted"] or job["cancelled"] or not self.approved or job["token"][:-1] != self.current[:-1] or job["token"][-1] <= self.delivered_commit:
            return None
        self.delivered_commit = job["token"][-1]
        self.next_seq += 1
        self.credit = self.next_seq
        self.frames.append(job["source"])
        return self.credit, job["source"]

    def release(self, seq):
        if self.credit == seq:
            self.credit = None
            if self.wanted:
                self.commit(*self.wanted)


class Model:
    """Reference state machine, not a substitute for C/runtime acceptance."""
    def __init__(self):
        self.generation = 0
        self.epoch = None
        self.approved = False
        self.sequence = 0
        self.pending = None

    def probe(self, valid):
        self.revoke()
        if valid:
            self.generation += 1
            self.epoch = self.generation
        return self.epoch

    def start(self, epoch):
        if epoch is None or epoch != self.epoch or self.approved:
            return False
        self.approved = True
        return True

    def frame(self, eligible):
        if not eligible:
            self.revoke()
        if not self.approved or self.pending is not None:
            return None
        self.sequence += 1
        self.pending = self.sequence
        return self.epoch, self.pending

    def release(self, seq):
        if seq == self.pending:
            self.pending = None

    def revoke(self):
        self.epoch = None
        self.approved = False
        self.pending = None


class Contract(unittest.TestCase):
    def test_xml_exact(self):
        interface = ET.parse(XML).getroot().find("interface")
        self.assertEqual(interface.attrib, {"name": "aurora_game_capture_v1", "version": "1"})
        requests = {x.attrib["name"]: [a.attrib["name"] for a in x.findall("arg")] for x in interface.findall("request")}
        self.assertEqual(requests, {"destroy": [], "probe": ["app_id", "game_pid"],
                                   "start": ["epoch_hi", "epoch_lo"], "release": ["seq_hi", "seq_lo"],
                                   "stop": ["epoch_hi", "epoch_lo"]})
        events = {x.attrib["name"]: [a.attrib["name"] for a in x.findall("arg")] for x in interface.findall("event")}
        self.assertEqual(events["eligible"], ["epoch_hi", "epoch_lo", "app_id", "game_pid", "width", "height"])
        self.assertEqual(events["frame"], ["epoch_hi", "epoch_lo", "seq_hi", "seq_lo", "commit_hi", "commit_lo",
                                           "pts_hi", "pts_lo", "width", "height", "stride", "format", "fd"])
        self.assertEqual(events["revoked"], ["epoch_hi", "epoch_lo", "reason"])
        self.assertEqual(interface.find("event[@name='frame']/arg[@name='fd']").attrib["type"], "fd")

    def test_production_order_and_no_output_copy(self):
        c, v = new_c(), new_wlr_c()
        for required in ("odin_menu_trusted", "scope_matches(cap)", "pin_pid", "focused_surface != cap->surface",
                         "ws->current.fullscreen != con", "root_for_each_container", "wlr_xdg_surface_for_each_surface",
                         "F_SEAL_WRITE", "O_RDONLY | O_CLOEXEC", "wlr_vk_game_frame_supported"):
            self.assertIn(required, c)
        for forbidden in ("wlr_output_read_pixels", "wlr_scene_output_commit", "wlr_screencopy", "wlr_texture_read_pixels"):
            self.assertNotIn(forbidden, c + v)
        commit = c.split("static void game_commit", 1)[1].split("static void probe_request", 1)[0]
        self.assertLess(commit.index("eligibility(cap)"), commit.index("!cap->approved"))
        self.assertLess(commit.index("!cap->approved"), commit.index("begin_wanted(cap)"))
        self.assertNotIn("wlr_vk_game_frame_cancel", commit)
        self.assertIn("WLR_SURFACE_STATE_BUFFER", commit)
        begin = c.split("static void begin_wanted", 1)[1].split("static void game_commit", 1)[0]
        begin_job = begin.index("wlr_vk_game_frame_begin(cap->surface)")
        for gate in ("eligibility(cap)", "pending_frame", "cap->outstanding",
                     "cap->surface->current.seq != cap->last_seq", "WLR_SURFACE_STATE_BUFFER"):
            self.assertLess(begin.index(gate), begin_job)
        for bind in ("p->source = cap->surface", "p->epoch = cap->epoch",
                     "p->commit_no = cap->commit_no", "p->pts = pts"):
            self.assertLess(begin.index(bind), begin_job)
        validate = c.split("static uint32_t pending_reason", 1)[1].split("static void finish_pending", 1)[0]
        for part in ["eligibility(cap)", "cap->surface != p->source", "p->commit_no <= cap->delivered_commit",
                     "p->pts <= cap->last_pts", "now >= p->deadline"]:
            self.assertIn(part, validate)
        self.assertNotIn("seal_frame(", commit)
        self.assertNotIn("wlr_vk_game_frame_read(", commit)
        self.assertNotIn("vkQueueSubmit", commit)
        tick = c.split("static int pending_tick", 1)[1].split("static void game_commit", 1)[0]
        self.assertLess(tick.index("pending_reason(p)"), tick.index("wlr_vk_game_frame_poll"))
        self.assertLess(tick.index("WLR_VK_GAME_FRAME_READY"), tick.index("seal_frame(cap"))
        self.assertLess(tick.index("seal_frame(cap"), tick.rindex("pending_reason(p)"))
        self.assertLess(tick.rindex("pending_reason(p)"), tick.index("send_frame"))
        reason = c.split("static uint32_t pending_reason(", 1)[1].split("static void finish_pending", 1)[0]
        for gate in ("active != cap", "!cap->approved", "cap->epoch != p->epoch",
                     "cap->outstanding", "cap->sequence == UINT64_MAX", "eligibility(cap)",
                     "cap->surface != p->source", "p->commit_no <= cap->delivered_commit",
                     "p->commit_no > cap->commit_no", "p->pts <= cap->last_pts",
                     "now < p->pts", "now >= p->deadline", "format != p->format"):
            self.assertIn(gate, reason)
        self.assertIn("wlr_vk_game_frame_cancel(p->job)", tick)
        delivery = tick.split("static void begin_wanted", 1)[0]
        self.assertIn("HI(p->commit_no), LO(p->commit_no), HI(p->pts), LO(p->pts)", delivery)
        self.assertNotRegex(delivery, r"\bp->(?:commit_no|pts)\s*=(?!=)")
        probe = c.split("static void probe_request(", 1)[1].split("static void start_request(", 1)[0]
        self.assertLess(probe.index("if (pending_frame || (active && active != cap))"),
                        probe.index("capture_revoke(cap, R(STOPPED), true)"))
        release = c.split("static void release_request(", 1)[1].split("static void stop_request(", 1)[0]
        self.assertIn("cap->outstanding == join(hi, lo) && peer(client) == cap->owner", release)
        revoke = c.split("static void capture_revoke(", 1)[1].split("void odin_capture_revoke_occluded", 1)[0]
        self.assertLess(revoke.index("cap->epoch = 0"), revoke.index("pending_frame->cap = NULL"))
        self.assertLess(revoke.index("pending_frame->cap = NULL"), revoke.index("send_revoked"))
        self.assertLess(revoke.index("cap->epoch = 0"), revoke.index("send_revoked"))
        patch = PATCH.read_text(encoding="utf-8")
        for hook in ("sway/lock.c", "sway/desktop/layer_shell.c", "sway/tree/view.c", "sway/desktop/xdg_shell.c"):
            self.assertIn(hook, patch)

    def test_private_revoke_symbol_does_not_shadow_unistd(self):
        c = new_c()
        self.assertEqual(c.count("static void capture_revoke("), 1)
        self.assertNotRegex(c, r"\brevoke\s*\(")
        self.assertGreater(c.count("capture_revoke("), 1)
        self.assertIn("odin_capture_revoke_occluded(void) { capture_revoke(", c)
        self.assertIn("odin_capture_revoke_locked(void) { capture_revoke(", c)

    def test_private_vulkan_sync_and_release_contract(self):
        v = new_wlr_c()
        for required in ("wlr_buffer_get_shm", "wlr_buffer_get_dmabuf", "VK_MEMORY_PROPERTY_PROTECTED_BIT",
                         "props.memoryTypeBits", "texture->buffer != client->source",
                         "surface->current.buffer != client->source", "sync->release_merger",
                         "wlr_buffer_lock(&client->base)", "wlr_linux_drm_syncobj_v1_state_signal_release_with_buffer",
                         "wlr_drm_syncobj_timeline_check", "SYNC_IOC_FILE_INFO", "info.status == 1",
                         "VK_QUEUE_FAMILY_FOREIGN_EXT", "VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL",
                         "vkCmdCopyImage(j->command, texture->image", "vkCmdCopyImageToBuffer(j->command, j->target",
                         "VK_ACCESS_HOST_READ_BIT", "vkGetFenceStatus", "VK_MEMORY_PROPERTY_HOST_COHERENT_BIT",
                         "stage.last_timeline_point", "j->upload_point", "vkGetSemaphoreCounterValueKHR"):
            self.assertIn(required, v)
        begin = v.split("wlr_vk_game_frame_begin(", 1)[1].split("static int unprotected_mem", 1)[0]
        self.assertLess(begin.index("wlr_buffer_lock(client->source)"), begin.index("state_signal_release_with_buffer"))
        poll = v.split("wlr_vk_game_frame_poll(", 1)[1].split("wlr_vk_game_frame_read(", 1)[0]
        self.assertLess(poll.index("source_ready(j)"), poll.index("!submit(j)"))
        self.assertLess(poll.index("vkGetFenceStatus"), poll.rindex("release_source(j)"))
        self.assertIn("VK_NOT_READY) return WLR_VK_GAME_FRAME_PENDING", poll)
        self.assertNotIn("vkWaitForFences(", v)
        self.assertNotIn("vkWaitSemaphores", v)
        self.assertNotIn("vkDeviceWaitIdle(", v)
        read = v.split("wlr_vk_game_frame_read(", 1)[1].split("static void free_gpu", 1)[0]
        self.assertLess(read.index("!j->ready"), read.index("vkMapMemory"))
        self.assertIn("memset(data, 0, bytes)", read)
        self.assertIn("((uint8_t *)data)[i] = 0", read)

    def test_synthetic_red_green_never_composes_other_window(self):
        # Colors are synthetic bytes, no image files, renderer or real capture.
        red = bytes([0, 0, 255, 0]) * 16
        green = bytes([0, 255, 0, 0]) * 16
        token = (7, 9, 42, 101, 1001, 8, 1)  # owner/login/app/PID/birth/epoch/commit
        for game, other in [(red, green), (green, red)]:
            m = PrivateJobModel(); m.start(token)
            self.assertTrue(m.commit(token, game))
            self.assertTrue(m.acquire(True))
            seq, pixels = m.complete(True)
            self.assertEqual(pixels, game)
            self.assertNotEqual(pixels, other)
            self.assertFalse(m.commit(token, game))  # one outstanding
            m.release(seq + 1)
            self.assertFalse(m.commit(token, game))
            m.release(seq)
            self.assertFalse(m.commit(token, game))  # no replay of the acknowledged commit
            self.assertTrue(m.commit(token[:-1] + (2,), game))

    def test_synthetic_timeout_revoke_late_completion_and_identity_reuse(self):
        token = (7, 9, 42, 101, 1001, 8, 1)
        pixels = bytes([0, 0, 255, 0]) * 16
        # Reconnect, PID reuse, epoch change, different App, owner, newer commit.
        for axis in range(len(token)-1):
            changed = list(token); changed[axis] += 1; changed = tuple(changed)
            m = PrivateJobModel(); m.start(token); m.commit(token, pixels); m.acquire(True)
            self.assertFalse(m.commit(changed, bytes([0, 255, 0, 0]) * 16))
            self.assertIsNone(m.complete(True))
            self.assertEqual(m.frames, [])
        for reason in ("cover", "lock", "disconnect", "timeout", "destroy", "gpu-fault"):
            m = PrivateJobModel(); m.start(token); m.commit(token, pixels); m.acquire(True)
            if reason in ("timeout", "gpu-fault"):
                self.assertIsNone(m.complete(False))
            else:
                m.revoke()
            self.assertTrue(m.job["pinned"])
            self.assertIsNone(m.complete(True))
            self.assertIsNone(m.job)
            self.assertEqual(m.frames, [])
        m = PrivateJobModel(); m.start(token); m.commit(token, pixels)
        self.assertFalse(m.acquire(False))  # denied acquire, no submit
        self.assertIsNone(m.job)
        self.assertEqual(m.frames, [])

    def test_synthetic_pressure_never_accumulates_jobs(self):
        m = PrivateJobModel()
        token = (7, 9, 42, 101, 1001, 8, 1)
        m.start(token)
        self.assertTrue(m.commit(token, b"fixture")); m.acquire(True)
        first = m.job
        for n in range(2, 1002):
            next_token = token[:-1] + (n,)
            self.assertFalse(m.commit(next_token, b"new"))
            self.assertIs(m.job, first)
        seq, frame = m.complete(True)
        self.assertEqual((frame, m.delivered_commit), (b"fixture", 1))
        self.assertEqual(m.frames, [b"fixture"])
        m.release(seq)
        self.assertEqual(m.job["token"][-1], 1001)  # one deferred demand, no backlog
        m.acquire(True)
        self.assertFalse(m.commit(token[:-1]+(1002,), b"not-new", buffer=False))
        self.assertEqual(m.complete(True)[1], b"new")
        self.assertEqual(m.delivered_commit, 1001)

    def test_synthetic_newer_same_epoch_preserves_pinned_frame_but_revoke_drops_it(self):
        original = (7, 9, 42, 101, 1001, 8, 1)
        successor = original[:-1] + (2,)
        old_bytes, new_bytes = b"original", b"successor"
        for revoke in (False, True):
            with self.subTest(revoke=revoke):
                m = PrivateJobModel()
                m.start(original)
                self.assertTrue(m.commit(original, old_bytes))
                self.assertTrue(m.acquire(True))
                pinned = m.job
                self.assertFalse(m.commit(successor, new_bytes))
                self.assertEqual(m.current, successor)
                self.assertIs(m.job, pinned)
                self.assertEqual((pinned["token"], pinned["source"]), (original, old_bytes))
                if revoke:
                    m.revoke()
                    self.assertIsNone(m.wanted)
                    self.assertIs(m.job, pinned)
                    self.assertTrue(pinned["pinned"])
                    self.assertIsNone(m.complete(True))
                    self.assertIsNone(m.job)
                    self.assertIsNone(m.credit)
                    self.assertEqual((m.delivered_commit, m.frames), (0, []))
                else:
                    seq, frame = m.complete(True)
                    self.assertEqual((frame, m.delivered_commit), (old_bytes, 1))
                    self.assertEqual(m.frames, [old_bytes])
                    m.release(seq + 1)
                    self.assertIsNone(m.job)
                    self.assertEqual(m.credit, seq)
                    m.release(seq)
                    self.assertEqual(m.job["token"], successor)
                    self.assertTrue(m.acquire(True))
                    self.assertEqual(m.complete(True)[1], new_bytes)
                    self.assertEqual((m.delivered_commit, m.frames), (2, [old_bytes, new_bytes]))
    def rust_region(self, source, start, end):
        _, begin, rest = source.partition(start)
        region, finish, _ = rest.partition(end)
        self.assertTrue(begin and finish, f"missing Rust contract region: {start} … {end}")
        return "".join("".join(line.split()) for line in region.splitlines()
                       if not line.lstrip().startswith("//"))

    def assert_steps_in_order(self, code, *steps):
        offset = 0
        for step in steps:
            found = code.find(step, offset)
            self.assertGreaterEqual(found, 0, f"missing or out-of-order contract step: {step}")
            offset = found + len(step)

    def assert_cover_does_not_publish(self, code):
        for forbidden in ("persist_stage_noclobber", "publish_closed_manual(",
                          "finalize_manual_recording_with_permit(", "publish_finished_clip(",
                          ".publish(", "enqueue_replay(", "record_scoped_save_receipt",
                          "save_sealed_manual(", "save_covered_replay_scoped("):
            self.assertNotIn(forbidden, code, f"automatic publication path: {forbidden}")

    def manual_cover_regions(self, source):
        return {
            "stop": self.rust_region(source, "fn seal_manual_for_cover(", "fn sealed_manual_ticket("),
            "close": self.rust_region(source, "fn close_manual(", "fn finish("),
            "save": self.rust_region(source, "fn save_sealed_manual(", "fn clear_sealed_replay("),
        }

    def assert_manual_cover_contract(self, stop, close, save):
        self.assert_cover_does_not_publish(stop)
        self.assert_cover_does_not_publish(close)
        self.assertNotIn("child.finish(", stop)
        self.assertEqual(stop.count("child.close_manual("), 1)
        before, spawned, worker_and_tail = stop.partition(".spawn(move||{")
        self.assertTrue(spawned, "cover must close the private encoder off the UI thread")
        worker, closed, after = worker_and_tail.partition("}).map_err(")
        self.assertTrue(closed, "cover close worker startup must return a result")
        self.assertRegex(before, r"if!self\.consent\.as_ref\(\)\.is_some_and\(CaptureGrant::fence_ordinary_cover\)"
                                 r"\{self\.observe_running_scope\(None\);returnErr\([^;]*\);\}")
        self.assert_steps_in_order(
            before, "CaptureGrant::fence_ordinary_cover", "self.revoke_save_permits();",
            "self.revoke_capture();", "self.observed=None;", "self.state=RecordingState::Idle;",
            "letmutchild=self.child.lock()", ".take()", "letclosed=std::thread::Builder::new()",
        )
        self.assert_steps_in_order(
            worker, "let_guard=guard;", "letreceipt=child.close_manual()?;",
            "letstamp=TrimSourceStamp::read(&part)?;",
            'ifstamp.len==0||stamp.len>remaining{returnErr(', "Ok((stamp,receipt))",
        )
        self.assert_steps_in_order(
            close, "if!self.finish(){returnErr(", "worker.finalized_frames()",
            ".ok_or(", "Ok(ManualCaptureReceipt{audio,frames})",
        )
        self.assertRegex(after, r'^\|_\|"[^"]*"\)\?;')
        self.assert_steps_in_order(
            after, "letticket=next_recording_save_job();", "letexpires=Instant::now()+Duration::from_secs(20);",
            "self.sealed_manual=Some(SealedManual{scope:scope.clone(),ticket,expires,",
            "remaining,closed});", "Ok(ticket)",
        )
        self.assertRegex(save, r"ifself\.sealed_manual_ticket\(scope\)!=Some\(ticket\)"
                              r"\{returnErr\([^;]*\);\}")
        self.assertRegex(save, r"let\(stamp,receipt\)=frozen\.closed\.join\(\)\.map_err\([^;]*\)\?\?;")
        self.assert_steps_in_order(
            save, "sealed_manual_ticket(scope)!=Some(ticket)", "self.sealed_manual.take()",
            "PublicationPermit::through(Some(frozen.expires))", "st.save_permits.insert(ticket,permit.clone())",
            ".spawn(move||{", "frozen.closed.join()", "ifstamp!=TrimSourceStamp::read(&frozen.staging)?"
            "||stamp.len>frozen.remaining{returnErr(", "publish_closed_manual(receipt,",
            "ffmpeg,&permit,Some(&save_scope),ticket,Some(stamp),Some(quota))",
            "record_scoped_save_receipt(",
        )
        self.assertEqual(save.count("publish_closed_manual("), 1)

    def test_cover_api_has_no_automatic_publication_path(self):
        source = (ROOT / "apps/desktop/src/bigpicture/system/recording.rs").read_text(encoding="utf-8")
        self.assert_manual_cover_contract(**self.manual_cover_regions(source))

        fence = self.rust_region(source, "fn fence_ordinary_cover(", "fn fence_manual_stop(")
        self.assert_steps_in_order(fence, "self.seen.lock()", "CAPTURE_LEASE_MS", "returnfalse;}",
                                   "self.ordinary_cover.store(true,Ordering::Release);", "*seen=None;",
                                   "self.clock.1.store(0,Ordering::Release);")
        revoke = self.rust_region(source, "fn revoke_capture(", "fn sync_async_state(")
        self.assert_steps_in_order(revoke, "self.consent.take()", "g.revoke();", "self.capture_scope=None;")
        ticket = self.rust_region(source, "fn sealed_manual_ticket(", "fn discard_sealed_manual(")
        self.assertIn(".filter(|s|&s.scope==scope&&Instant::now()<s.expires).map(|s|s.ticket)", ticket)
        self.assert_cover_does_not_publish(self.rust_region(
            source, "fn fence_replay_for_cover(", "fn covered_replay_offer_ms("))

        ui = (ROOT / "apps/desktop/src/bigpicture/mod.rs").read_text(encoding="utf-8")
        cover = self.rust_region(ui, "fn seal_recording_tail(", "fn covered_replay_for_launch(")
        self.assert_cover_does_not_publish(cover)
        self.assert_steps_in_order(cover, "manager.seal_manual_for_cover(&scope)",
                                   "ui.remember_manual_seal(scope,ticket,now)")
        explicit = self.rust_region(ui, "RecordingUiAction::SaveManual(ticket) | RecordingUiAction::DiscardManual(ticket)",
                                    "RecordingUiAction::SaveCoveredReplay(ticket)")
        self.assert_steps_in_order(
            explicit, "ifexpected!=ticket||manager.sealed_manual_ticket(&scope)!=Some(ticket)",
            "ifmatches!(action,RecordingUiAction::DiscardManual(_))",
            "manager.discard_sealed_manual(&scope,ticket)", "}else{",
            "manager.save_sealed_manual(&scope,ticket)?;",
        )
        self.assertIn("if next.is_none() || self.covered", source)
        self.assertIn("g.valid() && g.budget()>0 && Arc::ptr_eq", source)
        self.assertIn("self.max_bytes.fetch_min(bytes", source)

    def test_manual_cover_contract_rejects_protection_regressions(self):
        source = (ROOT / "apps/desktop/src/bigpicture/system/recording.rs").read_text(encoding="utf-8")
        good = self.manual_cover_regions(source)
        self.assert_manual_cover_contract(**good)
        # Mutate only in-memory source text. No Rust code, recorder or media is run.
        cases = (
            ("late revocation", "stop", "self.revoke_capture();", "", "revoke_capture"),
            ("ignored close result", "stop", "letreceipt=child.close_manual()?;",
             "letreceipt=child.close_manual();", "close_manual"),
            ("automatic publication", "stop", "Ok((stamp,receipt))",
             "publish_closed_manual(receipt);Ok((stamp,receipt))", "automatic publication"),
            ("ignored encoder finish failure", "close", "if!self.finish(){returnErr(",
             "if!self.finish(){Ok(", "self.finish"),
            ("missing expiry-bound permission", "save", "PublicationPermit::through(Some(frozen.expires))",
             "PublicationPermit::new()", "PublicationPermit"),
            ("unchecked worker result", "save", ")??;", ")?;", "frozen"),
            ("missing explicit ticket check", "save", "sealed_manual_ticket(scope)!=Some(ticket)",
             "sealed_manual_ticket(scope).is_none()", "sealed_manual_ticket"),
        )
        for label, region, original, replacement, reason in cases:
            with self.subTest(regression=label):
                self.assertEqual(good[region].count(original), 1)
                changed = {**good, region: good[region].replace(original, replacement, 1)}
                if label == "late revocation":
                    changed["stop"] = changed["stop"].replace(
                        ".spawn(move||{", ".spawn(move||{self.revoke_capture();", 1)
                self.assertNotEqual(changed[region], good[region])
                with self.assertRaisesRegex(AssertionError, reason):
                    self.assert_manual_cover_contract(**changed)

    @unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "offline fixture needs FFmpeg")
    def test_silent_synthetic_mkv_is_an_actual_decodable_path(self):
        # Independent container smoke, not a call to the Rust manager, device,
        # game socket or screen. The registered native manager test exercises
        # the receipt's actual fallback path when its real remux is rejected.
        with tempfile.TemporaryDirectory(prefix="w15-c11-mkv-") as private:
            actual = Path(private) / "anonymous.mkv"
            expected = actual.with_suffix(".mp4")
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                            "color=c=red:s=16x16:r=10:d=1", "-an", "-c:v", "ffv1",
                            str(actual)], check=True, timeout=15, capture_output=True)
            stream = subprocess.run(["ffprobe", "-v", "error", "-show_entries",
                "stream=codec_type:format=format_name,duration", "-of", "json", str(actual)],
                check=True, capture_output=True, timeout=10)
            result = json.loads(stream.stdout)
            self.assertEqual([x["codec_type"] for x in result["streams"]], ["video"])
            self.assertIn("matroska", result["format"]["format_name"])
            self.assertAlmostEqual(float(result["format"]["duration"]), 1.0, places=2)
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", str(actual),
                            "-map", "0:v:0", "-an", "-f", "null", "-"], check=True, timeout=10, capture_output=True)
            self.assertTrue(actual.is_file()); self.assertFalse(expected.exists())

    def test_workflow_pins_matching_private_pair(self):
        y = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("wlroots-0.20.2-game-capture.patch", y)
        self.assertLess(y.index('wlr_capture_patch='), y.index('meson setup wlr-build'))
        self.assertLess(y.index('menu_patch='), y.index('          capture_patch='))
        self.assertIn("wlr-capture-apply.log", y)
        self.assertIn("runtime_capture_test=NOT_RUN_BY_BUILD", y)
        self.assertIn('sha256sum "$wlr_capture_patch" "$capture_patch" "$capture_xml"', y)

    def test_epoch_revoked_before_approval_and_source_change(self):
        m = Model()
        first = m.probe(True)
        self.assertIsNone(m.frame(True))
        m.revoke()
        self.assertFalse(m.start(first))
        second = m.probe(True)
        self.assertNotEqual(first, second)
        self.assertTrue(m.start(second))
        self.assertFalse(m.start(second))
        epoch, seq = m.frame(True)
        self.assertEqual(epoch, second)
        self.assertIsNone(m.frame(True))
        m.release(seq + 1)
        self.assertIsNone(m.frame(True))
        m.release(seq)
        self.assertGreater(m.frame(True)[1], seq)
        self.assertIsNone(m.frame(False))
        self.assertFalse(m.start(second))
        self.assertIsNone(m.probe(False))
        self.assertIsNone(m.frame(True))

if __name__ == "__main__":
    unittest.main()
