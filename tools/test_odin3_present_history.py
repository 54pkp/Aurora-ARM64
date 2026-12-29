"""Offline producer contract + reference cases. No compositor/device, compilation,
or writes. Optional --source-root and --wlroots-root verify pinned local sources/patched interfaces in memory.
--emit-c-harness prints the actual patched C ring plus assertions for B3/B4;
that gate may separately compile/run it. The Python model is not a C/runtime PASS.
"""
from pathlib import Path
import argparse
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
EXP = ROOT / "packaging/odin3/experiments"
LIVE = EXP / "sway-1.12-live-output.patch"
CAP = 120
TTL = 2_000_000_000
TEXT = LIVE.read_text(encoding="utf-8")
SOURCE_ROOT = None
WLROOTS_ROOT = None


def header():
    part = TEXT.split("diff --git a/include/sway/odin-present-series.h "
                      "b/include/sway/odin-present-series.h\n", 1)[1]
    part = part.split("\ndiff --git ", 1)[0]
    return "".join(line[1:] + "\n" for line in part.splitlines()
                   if line.startswith("+") and not line.startswith("+++ "))


class Reference:
    """Independent, deliberately small behavioral oracle, not a runtime fixture."""
    def __init__(self):
        self.epoch = 0
        self.gap()

    def gap(self):
        self.epoch += 1
        self.frame = self.consumed = 0
        self.pending = None
        self.build = self.sample = False
        self.direct = False
        self.frames = []

    @staticmethod
    def fresh(now, ts):
        return 0 < ts <= now and now - ts <= TTL

    def expire(self, now):
        if ((self.frames and not self.fresh(now, self.frames[-1][2]))
                or (self.pending and not self.fresh(now, self.pending[2]))):
            self.gap()

    def attach(self, now, valid=True, *, attachment=True):
        self.expire(now)
        if not attachment:  # e.g. surface state-only
            return
        if (not valid or not now or
                (self.frame > self.consumed and
                 (not self.pending or self.frame != self.pending[0]))):
            self.gap()
        if valid and now:
            self.frame += 1

    def begin(self, now):
        self.expire(now)
        if self.build:
            self.gap()
        self.sample = False
        self.build = self.frame > self.consumed and (
            not self.pending or self.frame != self.pending[0])

    def sampled(self, valid=True, direct=False):
        if self.build:
            if not valid or self.sample:
                self.gap()
            else:
                self.sample, self.direct = True, direct

    def submit(self, seq, ns, valid=True, direct=False):
        if self.pending or not valid or (self.build and (
                not self.sample or self.direct != direct or not seq or not ns
                or self.frame != self.consumed + 1)):
            self.gap()
        elif not self.build:
            if self.frame > self.consumed:
                self.gap()
        else:
            self.pending = self.frame, seq, ns, self.direct
            self.build = self.sample = False

    def present(self, seq, ns, now, valid=True, zero_copy=False):
        if not self.pending:
            return
        source, expected, sent, direct = self.pending
        if (not valid or seq != expected or direct and not zero_copy
                or not self.fresh(now, ns) or not self.fresh(now, sent)
                or ns < sent or (self.frames and
                    (ns <= self.frames[-1][2] or
                     not self.fresh(now, self.frames[-1][2])))):
            self.gap()
        else:
            self.frames = (self.frames + [(source, seq, ns)])[-CAP:]
            self.consumed, self.pending = source, None

    def read(self, now):
        self.expire(now)
        return [f for f in self.frames if self.fresh(now, f[2])]

    def frame_at(self, commit, t, direct=False):
        self.attach(t)
        self.begin(t)
        self.sampled(direct=direct)
        self.submit(commit, t + 1, direct=direct)
        self.present(commit, t + 2, t + 3, zero_copy=direct)


class History(unittest.TestCase):
    def test_real_intervals_ignore_output_and_hud(self):
        r = Reference()
        for seq, ns in [(10, 100), (12, 150), (19, 211)]:
            r.frame_at(seq, ns)
            r.attach(ns + 3, attachment=False)
            r.begin(ns + 3); r.sampled()
            r.submit(seq + 1, ns + 4)
            r.present(seq + 1, ns + 5, ns + 6)
        self.assertEqual(r.read(220), [(1, 10, 102), (2, 12, 152), (3, 19, 213)])

    def test_pipelined_next_attach_preserves_exact_queued_frame(self):
        r = Reference()
        r.attach(1); r.begin(1); r.sampled(direct=True)
        r.submit(2, 2, direct=True)
        r.attach(3)
        r.present(2, 4, 5, zero_copy=True)
        r.begin(6); r.sampled(); r.submit(9, 7)
        r.present(9, 8, 9)
        self.assertEqual(r.read(9), [(1, 2, 4), (2, 9, 8)])

    def test_unsubmitted_drop_and_duplicate_sample_break_series(self):
        r = Reference(); r.frame_at(1, 100); old = r.epoch
        r.attach(104); r.attach(105)
        self.assertGreater(r.epoch, old); self.assertFalse(r.frames)
        r.begin(106); r.sampled(); r.sampled()
        self.assertFalse(r.frames); self.assertFalse(r.pending)

    def test_bad_import_missing_sample_and_failed_build(self):
        for kind in ("bad_import", "not_rendered", "build_abort"):
            with self.subTest(kind=kind):
                r = Reference(); r.frame_at(1, 10)
                r.attach(20, valid=kind != "bad_import")
                if kind != "bad_import":
                    r.begin(20)
                    if kind == "build_abort":
                        r.sampled()
                        r.gap()
                    else:
                        r.submit(2, 21)
                self.assertFalse(r.frames)
                self.assertIsNone(r.pending)

    def test_ambiguous_submissions_and_hardware_rejections(self):
        for action in (
            lambda r: r.submit(3, 15),
            lambda r: r.present(3, 15, 16),
            lambda r: r.present(2, 15, 16, valid=False),
            lambda r: r.present(2, 11, 16),  # old before submit
            lambda r: r.present(2, 17, 16),  # future
            lambda r: r.present(2, 0, 16),
            lambda r: r.present(2, 15 + TTL, 16 + TTL),
        ):
            r = Reference(); r.frame_at(1, 5)
            r.attach(10); r.begin(10); r.sampled(); r.submit(2, 12)
            action(r)
            self.assertFalse(r.frames)
            self.assertIsNone(r.pending)

    def test_direct_requires_zero_copy(self):
        r = Reference(); r.frame_at(1, 10)
        r.attach(20); r.begin(20); r.sampled(direct=True)
        r.submit(2, 21, direct=True)
        r.present(2, 22, 23)
        self.assertFalse(r.frames)
        r.frame_at(3, 30, direct=True)
        self.assertEqual([(1, 3, 32)], r.read(33))

    def test_bounds_expiry_and_activation_retirement(self):
        r = Reference()
        for i in range(CAP + 7):
            r.frame_at(i + 1, (i + 1) * 100)
        t = (CAP + 7) * 100 + 3
        self.assertEqual(len(r.read(t)), CAP)
        self.assertEqual(r.read(t)[0][0], 8)
        original_epoch = r.epoch
        self.assertEqual(r.read(t), r.read(t + 1))
        self.assertEqual(r.read(t + TTL + 3), [])
        self.assertGreater(r.epoch, original_epoch)
        r.frame_at(900, t + TTL + 6)
        r.gap()  # scope/output/session reactivation
        self.assertEqual(r.read(t + TTL + 9), [])

    def test_old_ack_after_revocation_never_revives(self):
        r = Reference()
        r.attach(10); r.begin(10); r.sampled(); r.submit(1, 11)
        r.gap()
        r.present(1, 12, 13)
        self.assertEqual([], r.read(13))


class Contract(unittest.TestCase):
    def test_read_only_and_join_anchors(self):
        for anchor in (
            "active == in && in->epoch && !in->restoring",
            "eligible(in) && geometry_same(in)",
            "WLR_SURFACE_STATE_BUFFER",
            "imported->source == attached",
            "pixman_region32_not_empty(&in->surface->buffer_damage)",
            "in->buffer->primary_output == event->output",
            "event->output == in->output->scene_output",
            "state->buffer == out->live_submit_buffer",
            "event->output->commit_seq == out->live_submit_seq",
            "in->history_exact_source && state->buffer == in->surface->buffer->source",
            "e->commit_seq == e->output->commit_seq && e->presented",
            "WLR_OUTPUT_PRESENT_HW_CLOCK | WLR_OUTPUT_PRESENT_HW_COMPLETION",
            "WLR_OUTPUT_PRESENT_ZERO_COPY",
            "series_unwatch(in);",
            "series_gap(in); // even an off/on round trip",
            "series_watch(in);",
            "odin_series_reset(output);",
            "if (in == active) series_sampled(in, event);",
            "if (active == in) series_attached(in);",
            "if (active == in) series_output_commit(in, data);",
            "if (in && in->output == output && !committed) series_gap(in);",
        ):
            self.assertIn(anchor, TEXT)
        self.assertIn("#define ODIN_SERIES_CAP 120u", header())
        self.assertIn("#define ODIN_SERIES_TTL UINT64_C(2000000000)", header())
        self.assertNotIn("refresh", header())

    def test_only_opaque_numeric_series_payload(self):
        body = TEXT.split("+struct json_object *odin_series_json(struct sway_output *output) {", 1)[1]
        body = body.split("\ndiff --git ", 1)[0]
        keys = re.findall(r'json_object_object_add\((?:obj|frame), "([^"]+)"', body)
        self.assertEqual(set(keys), {"version", "valid", "activation",
            "resource_epoch", "output_generation", "series_epoch", "ttl_ns",
            "source_seq", "commit_seq", "present_ns", "frames"})
        self.assertNotIn("json_object_new_string", body)
        self.assertIn("valid ? in->epoch : 0", body)
        self.assertIn("valid ? in->generation : 0", body)
        self.assertIn("if (!odin_series_fresh(now, stamp->present_ns)) continue;", body)
        self.assertIn('"aurora_live_output", evidence', TEXT)
        self.assertIn('"aurora_game_present_series", odin_series_json(output)', TEXT)


    def test_wlroots_pinned_source_contract_if_requested(self):
        if WLROOTS_ROOT is None:
            self.skipTest("use --wlroots-root with pinned 0.20.2 tree")
        w = WLROOTS_ROOT
        def source(path):
            return (w / path).read_text(encoding="utf-8")
        self.assertIn("972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343",
                      source("hash-info.txt"))
        compositor = source("types/wlr_compositor.c")
        for marker in (
            "state->committed = next->committed",
            "bool invalid_buffer = next->committed & WLR_SURFACE_STATE_BUFFER",
            "wlr_client_buffer_apply_damage(surface->buffer",
            "surface->current.buffer = NULL;",
            "Failed to upload buffer",
            "wl_signal_emit_mutable(&surface->events.commit, surface)",
        ):
            self.assertIn(marker, compositor)
        self.assertLess(compositor.index("wl_signal_emit_mutable(&surface->events.commit, surface)"),
                        compositor.index("// Release the buffer after emitting the commit event"))
        scene = source("types/scene/wlr_scene.c")
        for marker in (
            "wlr_render_pass_add_texture(data->render_pass",
            "wl_signal_emit_mutable(&scene_buffer->events.output_sample, &sample_event)",
            ".direct_scanout = false", ".direct_scanout = true",
            "wlr_buffer = client_buffer->source",
            "wlr_output_state_set_buffer(&pending, wlr_buffer)",
            "wl_signal_emit_mutable(&buffer->events.output_sample, &sample_event)",
        ):
            self.assertIn(marker, scene)
        self.assertIn("struct wlr_scene_output_sample_event", source("include/wlr/types/wlr_scene.h"))
        self.assertIn("struct wlr_scene_output *primary_output", source("include/wlr/types/wlr_scene.h"))
        self.assertIn("struct wlr_buffer *source", source("include/wlr/types/wlr_buffer.h"))
        self.assertIn("struct wlr_output_event_present", source("include/wlr/types/wlr_output.h"))
        self.assertIn("WLR_OUTPUT_PRESENT_HW_COMPLETION", source("include/wlr/types/wlr_output.h"))
        self.assertIn("struct wl_signal active;", source("include/wlr/backend/session.h"))

    def test_exact_stack_if_requested(self):
        if SOURCE_ROOT is None:
            self.skipTest("use --source-root with pinned Sway tree for strict replay")
        verify_stack(SOURCE_ROOT)


def read(p): return p.read_text(encoding="utf-8")
def apply_patchset(files, text, name, allow_offset=False):
    lines=text.splitlines(keepends=True); i=0; old=new=None; delta=0
    while i<len(lines):
        l=lines[i]; i+=1
        if l.startswith("--- "):
            old=l[4:].strip()
            assert lines[i].startswith("+++ "), (name,l)
            new=lines[i][4:].strip(); i+=1
            path=(new if new!="/dev/null" else old)[2:]
            if old=="/dev/null": assert path not in files, (name,path); files[path]=[]
            elif path not in files: files[path]=read(UP/path).splitlines(keepends=True)
            delta=0
        elif l.startswith("@@ "):
            m=re.match(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@",l)
            assert m, (name,l)
            start,n,newstart,newn=[int(v or 1) for v in m.groups()]
            before=[];after=[]
            while i<len(lines) and lines[i][0] in " +-" and not (lines[i].startswith("--- ") and len(before)==n and len(after)==newn):
                v=lines[i]; i+=1
                if v[0]!="+" : before.append(v[1:])
                if v[0]!="-" : after.append(v[1:])
                if len(before)==n and len(after)==newn: break
            assert len(before)==n and len(after)==newn,(name,path,l,len(before),len(after))
            at=(start-1 if n else start)+delta
            cur=files[path]
            if cur[at:at+n]!=before:
                if not allow_offset: raise AssertionError((name,path,l,at,cur[at:at+min(n,4)],before[:4]))
                hits=[k for k in range(len(cur)-n+1) if cur[k:k+n]==before]
                assert len(hits)==1,(name,path,l,hits)
                at=hits[0]
            cur[at:at+n]=after; delta=at-(start-1 if n else start)+newn-n
    return files
def base():
    files={}
    for p in ("text-input","presentation","titleless-stack","odin-menu","game-capture","game-input","game-scaling"):
        if p=="presentation": files["include/sway/odin-present.h"]=read(EXP/"odin-present.h").splitlines(keepends=True)
        apply_patchset(files,read(EXP/f"sway-1.12-{p}.patch"),p,p in ("text-input","presentation","titleless-stack"))
        print("applied",p)
    return files

def verify_stack(source):
    global UP
    UP = source
    info = read(UP / "hash-info.txt")
    assert "88869399f421d9180dd8b6ed0b5a1f4a3585d252" in info
    assert "ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676" in info
    order = (ROOT / ".github/workflows/odin3-rotation.yml").read_text(encoding="utf-8")
    markers = ["sway-1.12-text-input.patch", "sway-1.12-presentation.patch",
               "sway-1.12-titleless-stack.patch", 'menu_patch=', 'capture_patch=',
               'input_patch=', 'scaling_patch=', 'live_patch=', 'sdr_tear_patch=']
    order = order[order.index('tar -xzf sway.tar.gz'):]
    offsets = [order.index(m) for m in markers]
    assert offsets == sorted(offsets)
    files = base()
    apply_patchset(files, TEXT, "live-output")
    apply_patchset(files, read(EXP / "sway-1.12-odin-sdr-tear.patch"), "sdr-tear")
    assert any('odin_series_json(output)' in line for line in files["sway/ipc-json.c"])
    print("exact live-output and downstream sdr-tear context; no fuzz/offset")

C_HARNESS = "\n#include <assert.h>\nstatic void frame(struct odin_series *s, uint32_t seq, uint64_t t, bool direct) {\n\todin_series_attach(s, t, true);\n\todin_series_begin(s, t);\n\todin_series_sample(s, direct, true);\n\todin_series_submit(s, seq, t + 1, true, direct);\n\todin_series_complete(s, seq, t + 2, t + 3, true, direct);\n}\nint main(void) {\n\tstruct odin_series s = {0};\n\todin_series_gap(&s, 1);\n\tframe(&s, 10, 100, false);\n\todin_series_begin(&s, 105);\n\todin_series_sample(&s, false, true);\n\todin_series_submit(&s, 11, 106, true, false);\n\todin_series_complete(&s, 11, 107, 108, true, false);\n\tassert(s.count == 1);\n\todin_series_attach(&s, 150, true);\n\todin_series_begin(&s, 150);\n\todin_series_sample(&s, true, true);\n\todin_series_submit(&s, 12, 151, true, true);\n\todin_series_attach(&s, 152, true);\n\todin_series_complete(&s, 12, 153, 154, true, true);\n\tassert(s.count == 2 && s.frames[1].source_seq == 2);\n\todin_series_begin(&s, 155);\n\todin_series_sample(&s, false, true);\n\todin_series_submit(&s, 13, 156, true, false);\n\todin_series_complete(&s, 13, 157, 158, true, false);\n\tassert(s.count == 3 && s.frames[2].source_seq == 3);\n\tassert(s.frames[2].present_ns == 157);\n\todin_series_attach(&s, 160, true);\n\todin_series_attach(&s, 161, true);\n\tassert(s.count == 0 && s.attached == 1);\n\todin_series_begin(&s, 162);\n\todin_series_sample(&s, false, true);\n\todin_series_sample(&s, false, true);\n\tassert(!s.building && s.count == 0);\n\tframe(&s, 20, 170, true);\n\todin_series_attach(&s, 180, true);\n\todin_series_begin(&s, 180);\n\todin_series_sample(&s, true, true);\n\todin_series_submit(&s, 21, 181, true, true);\n\todin_series_complete(&s, 21, 182, 183, true, false);\n\tassert(s.count == 0);\n\tframe(&s, 22, 190, false);\n\todin_series_attach(&s, 200, true);\n\todin_series_begin(&s, 200);\n\todin_series_sample(&s, false, true);\n\todin_series_submit(&s, 23, 201, true, false);\n\todin_series_complete(&s, 23, 202 + ODIN_SERIES_TTL, 203 + ODIN_SERIES_TTL, true, false);\n\tassert(s.count == 0);\n\tfor (unsigned i = 0; i < 127; ++i) frame(&s, 100+i, 1000+i*100, false);\n\tassert(s.count == ODIN_SERIES_CAP && s.frames[s.next].source_seq == 8);\n\tuint64_t previous = s.epoch;\n\todin_series_expire(&s, ODIN_SERIES_TTL + 14000);\n\tassert(s.count == 0 && s.epoch > previous);\n\todin_series_attach(&s, 2*ODIN_SERIES_TTL, true);\n\todin_series_begin(&s, 2*ODIN_SERIES_TTL);\n\todin_series_sample(&s, false, true);\n\todin_series_submit(&s, 300, 2*ODIN_SERIES_TTL + 1, true, false);\n\todin_series_gap(&s, 2);\n\todin_series_complete(&s, 300, 2*ODIN_SERIES_TTL + 2, 2*ODIN_SERIES_TTL + 3, true, false);\n\tassert(s.count == 0 && s.activation == 2);\n\treturn 0;\n}\n"

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--source-root", type=Path)
    parser.add_argument("--wlroots-root", type=Path)
    parser.add_argument("--emit-c-harness", action="store_true")
    args, rest = parser.parse_known_args()
    if args.emit_c_harness:
        print(header())
        print(C_HARNESS)
    else:
        SOURCE_ROOT = args.source_root
        WLROOTS_ROOT = args.wlroots_root
        unittest.main(argv=[sys.argv[0], *rest])
