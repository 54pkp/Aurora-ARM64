"""Offline source/receipt tests for the staged Sway viewport OWNER.

Pinned source only; no compiler, network, compositor or device. The independent
receipt and Fraction coordinate oracles are not C/runtime execution. Input
integration remains OPEN and the actual server admission gate must stay closed.
Set AURORA_QA_SWAY_ARCHIVE to the already-local exact archive.
"""
import hashlib
import os
import re
import tarfile
import unittest
from dataclasses import dataclass
from fractions import Fraction as Q
from pathlib import Path, PurePosixPath
import xml.etree.ElementTree as ET

from test_odin3_underscan_scene import (
    apply_exact, vendor_files, chain, centered, forward, inverse,
)

ROOT = Path(__file__).resolve().parents[1]
PACK = ROOT / "packaging/odin3/experiments"
SHA = "ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676"
SWAY = "sway-88869399f421d9180dd8b6ed0b5a1f4a3585d252"
ORDER = ("text-input", "presentation", "titleless-stack", "odin-menu",
         "game-capture", "game-input", "game-scaling", "live-output", "odin-sdr-tear")
OWNER = "sway/odin_output_viewport.c"
HEADER = "include/sway/odin_output_viewport.h"
OUTPUT = "sway/desktop/output.c"
XML = PACK / "aurora-output-viewport-v1.xml"
PATCH = PACK / "sway-1.12-underscan.patch"
OWNER_TOUCHED = {OWNER, HEADER, OUTPUT, "sway/server.c", "sway/lock.c",
                 "protocols/meson.build", "sway/meson.build"}
INPUT_TOUCHED = {OWNER, HEADER, "sway/input/cursor.c", "sway/input/seat.c",
                 "sway/input/seatop_default.c", "sway/input/seatop_down.c"}
TOUCHED = OWNER_TOUCHED | INPUT_TOUCHED
TOOL_NEW = {"include/sway/input/seat.h", "include/sway/input/tablet.h"}
TOOL_PATHS = TOOL_NEW | {HEADER, OWNER, "sway/input/cursor.c", "sway/input/seat.c", "sway/input/seatop_down.c"}
TOOL_PREFIX_BYTES = 147216
TOOL_PREFIX_SHA = "2374b04177b6e50c51cd8139cb9a1015933a083ce461e35fb694a225891a7014"
OWNER_PREFIX_BYTES = 31584
OWNER_PREFIX_SHA = "913a35c8787485184960e9a6d178cf6d64575b5e439f42cc0ffda017035a4ff9"
INPUT_PREFIX_BYTES = 65996
INPUT_PREFIX_SHA = "301bffbe4cdcb070e900833370580ff8ec7afa7f5fba1420aed494f0280e0cc7"


def archive_files():
    name = os.environ.get("AURORA_QA_SWAY_ARCHIVE")
    if not name:
        raise ValueError("explicit local pinned Sway archive required")
    path = Path(name)
    if hashlib.sha256(path.read_bytes()).hexdigest() != SHA:
        raise ValueError("bad Sway archive digest")
    files = {}
    with tarfile.open(path, "r:gz") as archive:
        for m in archive:
            p = PurePosixPath(m.name)
            if p.is_absolute() or ".." in p.parts or p.parts[0] != SWAY or not (m.isdir() or m.isfile()):
                raise ValueError("unsafe archive member")
            if m.isfile():
                name = PurePosixPath(*p.parts[1:]).as_posix()
                if name in files:
                    raise ValueError("duplicate archive file")
                files[name] = archive.extractfile(m).read()
    return files


def patch_units(files, raw):
    # live-output intentionally has multiple exact file units for the same
    # path. Apply each at original declared offsets, never context-search.
    headers = list(re.finditer(rb"^--- (?:a/[^\n]+|/dev/null)\n\+\+\+ b/[^\n]+\n", raw, re.M))
    if not headers or not raw.endswith(b"\n") or b"\r" in raw:
        raise ValueError("bad patch units")
    changed = set()
    for i,m in enumerate(headers):
        end = headers[i+1].start() if i+1 < len(headers) else len(raw)
        unit = b"".join(line for line in raw[m.start():end].splitlines(True)
                       if not line.startswith((b"diff --git ",b"new file mode ",b"index ")))
        files,touched = apply_exact(files,unit)
        changed |= touched
    return files,changed


def post_chain():
    files=archive_files()
    for name in ORDER:
        if name=="presentation":
            files["include/sway/odin-present.h"]=(PACK/"odin-present.h").read_bytes()
        files,_=patch_units(files,(PACK/f"sway-1.12-{name}.patch").read_bytes())
        if name in ("odin-menu","game-capture","game-input","game-scaling"):
            xml=f"aurora-{name}-v1.xml"
            files["protocols/"+xml]=(PACK/xml).read_bytes()
    return files


def only_body(code, start, end):
    a=code.index(start)
    return code[a:code.index(end,a+len(start))]


def ordered(code,*tokens):
    off=0
    for token in tokens:
        off=code.index(token,off)+len(token)


def owner_source_contract(code,output):
    guard=only_body(code,"static bool input_routes_integrated(", "static pid_t peer(")
    if "return false;" not in guard or "return true;" in guard:
        raise ValueError("input stage must remain closed")
    observe=only_body(code,"static void observe(", "static void apply(")
    apply=only_body(code,"static void apply(", "static void release(")
    ordered(observe,"!trusted(client)","!input_routes_integrated()","INPUT_NOT_INTEGRATED","return;","pin_pid(pid)","active=(struct owner)")
    ordered(apply,"!trusted(client)","!input_routes_integrated()","INPUT_NOT_INTEGRATED","goto reject;",
            "active.resource!=resource","seq!=active.request+1","!eligible()","wlr_scene_underscan_validate",
            "wlr_output_lock_attach_render","wlr_output_lock_software_cursors","schedule_full")
    commit=only_body(code,"void odin_viewport_commit(", "void odin_viewport_present(")
    present=only_body(code,"void odin_viewport_present(", "enum odin_viewport_map odin_viewport_input_map(")
    check=only_body(code,"bool odin_viewport_before_commit(", "void odin_viewport_commit(")
    ordered(check,"same_ticket","frame_current","WLR_OUTPUT_STATE_BUFFER","pending->buffer","prev_scanout","f->built_buffer=pending->buffer")
    ordered(commit,"!committed","frame_current","out->live_submit_buffer!=f->built_buffer",
            "out->live_submit_seq!=f->before_commit+1","WAIT_RESTORE_PRESENT","WAIT_INSET_PRESENT")
    if "send_applied" in commit or code.count("aurora_output_viewport_v1_send_applied(")!=1:
        raise ValueError("commit is not present")
    ordered(present,"event->output!=active.geo.wlr","event->commit_seq!=active.commit","physical && event->presented",
            "WLR_OUTPUT_PRESENT_ZERO_COPY","active.restore_activation!=out->odin_live.activation",
            "send_restored","clear_owner();return;","!positive || !eligible()","send_applied")
    ordered(output,"odin_scaling_prepare(output)","odin_viewport_prepare(output","wlr_scene_output_build_state",
            "odin_viewport_before_commit","bool committed = wlr_output_commit_state","odin_viewport_commit(output")
    if output.count("odin_scaling_prepare(output)")!=1:
        raise ValueError("game matrix must not be duplicated")


class OwnerSourceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.original=post_chain()
        raw=PATCH.read_bytes()
        prefix=raw[:OWNER_PREFIX_BYTES]
        if hashlib.sha256(prefix).hexdigest()!=OWNER_PREFIX_SHA:
            raise ValueError("signed OWNER prefix changed")
        cls.owner_only,cls.owner_touched=patch_units(cls.original,prefix)
        signed_input=raw[:INPUT_PREFIX_BYTES]
        if hashlib.sha256(signed_input).hexdigest()!=INPUT_PREFIX_SHA:
            raise ValueError("signed INPUT prefix changed")
        cls.input_only,cls.input_touched=patch_units(cls.original,signed_input)
        cls.release,cls.release_touched=patch_units(cls.input_only,raw[INPUT_PREFIX_BYTES:])
        cls.final,cls.touched=patch_units(cls.original,raw)
        cls.code=cls.final[OWNER].decode()
        cls.output=cls.final[OUTPUT].decode()

    def test_actual_pinned_chains_and_scope(self):
        self.assertEqual(self.touched,TOUCHED|TOOL_NEW)
        self.assertEqual({k for k in self.final if self.original.get(k)!=self.final[k]},TOUCHED|TOOL_NEW)
        self.assertEqual(self.final["sway/game_scaling.c"],self.original["sway/game_scaling.c"])
        # Keep the exact original OWNER proof, now check the separately signed
        # input increment as a distinct layer rather than weakening its scope.
        self.assertEqual(self.owner_touched,OWNER_TOUCHED)
        self.assertEqual(self.owner_only["sway/input/cursor.c"],self.original["sway/input/cursor.c"])
        self.assertEqual({k for k in self.final if self.owner_only.get(k)!=self.final[k]},INPUT_TOUCHED|TOOL_NEW)
        for k in OWNER_TOUCHED-INPUT_TOUCHED:
            self.assertEqual(self.final[k],self.owner_only[k])
        wlr,paths=chain(vendor_files())
        self.assertIn(b"wlr_scene_underscan_inverse",wlr["include/wlr/types/wlr_scene.h"])
        self.assertIn(b"const struct wlr_box *underscan",wlr["include/wlr/types/wlr_scene.h"])
        workflow=(ROOT/".github/workflows/odin3-rotation.yml").read_text(encoding="utf-8")
        self.assertIn(SHA,workflow)
        from test_odin3_underscan_scene import require_underscan_workflow_isolated
        require_underscan_workflow_isolated(workflow)

    def test_release_exact_distinct_layer(self):
        self.assertEqual(self.input_touched,TOUCHED)
        self.assertEqual(self.release_touched,INPUT_TOUCHED|TOOL_NEW)
        self.assertEqual(self.release,self.final)
        self.assertEqual({k for k in self.final if self.input_only.get(k)!=self.final[k]},INPUT_TOUCHED|TOOL_NEW)

    def test_release_pinned_touch_client_and_surface_lifetimes(self):
        wlr,_=chain(vendor_files())
        code=wlr["types/seat/wlr_seat_touch.c"].decode()
        surface=only_body(code,"static void touch_point_handle_surface_destroy(",
                          "static void touch_point_handle_client_destroy(")
        ordered(surface,"point->surface = NULL","wl_list_remove","wl_list_init")
        self.assertNotIn("touch_point_destroy(point)",surface)
        client=only_body(code,"static void touch_point_handle_client_destroy(",
                         "static struct wlr_touch_point *touch_point_create(")
        self.assertIn("touch_point_destroy(point)",client)
        ordered(only_body(code,"uint32_t wlr_seat_touch_notify_down(","uint32_t wlr_seat_touch_notify_up("),
                "grab->interface->down","if (!serial)","touch_point_destroy(point)","return 0")
        ordered(only_body(code,"void wlr_seat_touch_notify_cancel(","void wlr_seat_touch_notify_clear_focus("),
                "wl_cancel(grab, seat_client)","wl_list_for_each_safe","point->client == seat_client",
                "touch_point_destroy(point)")
        ordered(only_body(self.code,"static void detach_point(","static void detach_focus("),
                "wl_list_remove(&e->point_destroy.link)","e->point=NULL;e->delivered=false",
                "static void point_destroyed","detach_point(e)")
        # Point destruction does not discard the physical record. The exact
        # terminal edge is consumed by the filter, never routed to a new owner.
        self.assertNotIn("e->used=false",only_body(self.code,"static void point_destroyed(",
                                                  "static void detach_focus("))
        ordered(only_body(self.code,"bool odin_viewport_filter_edge(","void odin_viewport_finish_edge("),
                "!e->delivered","contacts.retired","phase==ODIN_VIEWPORT_UP","detach_point(e)",
                "*e=(struct viewport_edge){0}","return true")

    def test_release_before_owner_and_seat_lifetime(self):
        for a,b in (("static void clear_owner(", "static void retry_restore("),
                    ("static void revoke_owner(", "static void owner_lost(")):
            x=only_body(self.code,a,b)
            ordered(x,"active.retiring=true","active.seat && !active.dying",
                    "odin_viewport_retire_inputs(active.seat)",
                    "odin_viewport_down_retire(active.seat,false)","detach_owner()")
        late=only_body(self.code,"static void owner_lost(","void odin_viewport_seat_destroying(")
        ordered(late,"listener==&active.seat_destroy","active.dying=true","revoke_owner(SCOPE_LOST)")
        destroy=only_body(self.code,"void odin_viewport_seat_destroying(","static int tick(")
        ordered(destroy,"active.dying=true","before_wlr_destroy","odin_viewport_retire_inputs(seat)",
                "revoke_owner(SCOPE_LOST)","detach_owner()","!before_wlr_destroy",
                "forget_pointer()","detach_point","contacts=(struct viewport_inputs){0}",
                "odin_viewport_down_retire(seat,true)")
        seat=self.final["sway/input/seat.c"].decode()
        ordered(only_body(seat,"void seat_destroy(","static void handle_seat_destroy("),
                "odin_viewport_seat_destroying(seat,true)","wlr_seat_destroy")
        ordered(only_body(seat,"static void handle_seat_destroy(","void seat_idle_notify_activity("),
                "odin_viewport_seat_destroying(seat,false)","sway_cursor_destroy","free(seat)")

    def test_exact_patch_reapply_and_offset_rejected(self):
        with self.assertRaises(ValueError): patch_units(self.final,PATCH.read_bytes())
        wrong=dict(self.original)
        wrong[OUTPUT]=b"\n"+wrong[OUTPUT]
        with self.assertRaises(ValueError): patch_units(wrong,PATCH.read_bytes())
        with self.assertRaises(ValueError): patch_units(archive_files(),PATCH.read_bytes())

    def test_xml_and_private_gate(self):
        it=ET.parse(XML).getroot().find("interface")
        self.assertEqual(it.attrib,{"name":"aurora_output_viewport_v1","version":"1"})
        req={r.attrib["name"]:[a.attrib["name"] for a in r.findall("arg")] for r in it.findall("request")}
        self.assertEqual(req,{"destroy":[], "observe":["output","owner_surface"],
                             "apply":["epoch","generation","activation_hi","activation_lo","seq","x","y","width","height"],
                             "release":["epoch","generation","seq"]})
        self.assertEqual({e.attrib["name"] for e in it.findall("event")},
                         {"ready","applied","unavailable","rejected","revoked","restored"})
        self.assertIn("odin_viewport_global(global)",self.final["sway/server.c"].decode())
        self.assertIn("return !security_context && odin_menu_trusted(client)",self.final["sway/server.c"].decode())
        self.assertIn("aurora-output-viewport-v1.xml",self.final["protocols/meson.build"].decode())
        self.assertIn("odin_output_viewport.c",self.final["sway/meson.build"].decode())

    def test_actual_owner_receipt_and_negative_source_controls(self):
        owner_source_contract(self.code,self.output)
        for a,b in (("return false;\n}\nstatic pid_t peer","return true;\n}\nstatic pid_t peer"),
                    ("event->commit_seq!=active.commit","false"),
                    ("out->live_submit_buffer!=f->built_buffer","false"),
                    ("!positive || !eligible()","false"),
                    ("active.restore_activation!=out->odin_live.activation","false")):
            bad=self.code.replace(a,b,1)
            self.assertNotEqual(bad,self.code)
            with self.assertRaises(ValueError):owner_source_contract(bad,self.output)
        self.assertIn("wl_signal_add(&active.session->events.active",self.code)

        self.assertIn("wl_signal_add(&active.session->events.destroy",self.code)
        self.assertIn("wl_signal_add(&seat->wlr_seat->events.destroy",self.code)
        self.assertIn("wlr_output_lock_software_cursors(active.geo.wlr,false)",self.code)
        self.assertIn("wlr_output_lock_attach_render(active.geo.wlr,false)",self.code)
        self.assertIn("opts->underscan=restore?NULL:&frame->inner",self.code)
        self.assertNotIn("wlr_output_commit_state(",self.code)
        self.assertNotIn("getenv(",self.code)

    def test_input_inverse_forward_without_second_output_rotation(self):
        self.assertIn("wlr_scene_underscan_inverse",self.code)
        self.assertIn("wlr_scene_underscan_forward",self.code)
        body=only_body(self.code,"enum odin_viewport_map odin_viewport_input_map(", "static void observe(")
        self.assertIn("if (!ok) return ODIN_VIEWPORT_REJECT",body)
        self.assertNotIn("wlr_box_transform",body)
        self.assertIn("active.phase!=INSET",body)
        # The independent oracle works in already transformed output pixels,
        # then inverse game mapping once. Rotated/flipped odd output sizes
        # are observed dimensions, not a second transformation in input.
        for transform in range(8):
            w,h=(751,1281) if transform%2 else (1281,751)
            box=centered(w,h,Q(4,5))
            dpi=Q(5,4)
            gx,gy=Q(7),Q(11)
            game_scale=Q(3,2)
            for sx,sy in [(Q(0),Q(0)),(Q(31,2),Q(17,3)),(Q(71),Q(36))]:
                scene=(gx+sx*game_scale,gy+sy*game_scale)
                physical=(scene[0]*dpi,scene[1]*dpi)
                projected=forward(box,w,h,*physical)
                self.assertIsNotNone(projected)
                lx,ly=(-35+projected[0]/dpi,19+projected[1]/dpi)
                # Physical cursor coordinates are layout coordinates at this
                # point, already incorporating output transform selection.
                source=inverse(box,w,h,(lx+35)*dpi,(ly-19)*dpi)
                self.assertEqual(source,physical)
                self.assertEqual(((source[0]/dpi-gx)/game_scale,(source[1]/dpi-gy)/game_scale),(sx,sy))
                self.assertNotEqual(inverse(box,w,h,*source),physical)
            l,t,bw,bh=box
            for px,py in [(l-1,t),(l,t-1),(l+bw,t),(l,t+bh)]:
                self.assertIsNone(inverse(box,w,h,px,py))


@dataclass(frozen=True)
class Witness:
    owner: int
    resource: int
    session: int
    output: int
    topology: int
    mode: int
    transform: int
    epoch: int
    generation: int
    activation: int


class ReceiptOracle:
    """Independent policy oracle, not execution of the C owner.

    The hypothetical integrated case tests the contract after a future
    independently verified input gate; the actual C stage must reject it.
    """
    def __init__(self, input_ready=False):
        self.input_ready=input_ready
        self.token=None
        self.phase="empty"
        self.seq=0
        self.commit_id=0
        self.refs=0

    def observe(self,w):
        if not self.input_ready or self.token is not None:
            return False
        self.token=w
        self.phase="observed"
        return True

    def apply(self,w,seq):
        if not self.input_ready or self.token!=w or self.phase not in ("observed","applied") or seq!=self.seq+1:
            return False
        self.seq=seq
        self.refs=2
        self.phase="build"
        return True

    def commit(self,w,seq,commit_id,composite=True,success=True,restore=False):
        if self.token!=w or seq!=self.seq or commit_id<=0:
            return False
        if self.phase!=("restore_build" if restore else "build"):
            return False
        if not composite or not success:
            self.revoke()
            return False
        self.commit_id=commit_id
        self.phase="restore_present" if restore else "present"
        return True

    def present(self,w,seq,commit_id,positive=True,hardware=True,zero_copy=False):
        if self.token!=w or seq!=self.seq or commit_id!=self.commit_id or self.phase not in ("present","restore_present"):
            return None
        if not positive or not hardware or zero_copy:
            self.revoke()
            return None
        if self.phase=="restore_present":
            self.refs=0
            self.phase="empty"
            self.token=None
            return "restored"
        self.phase="applied"
        return "applied"

    def revoke(self):
        self.commit_id=0
        self.phase="restore_build" if self.refs else "empty"
        if not self.refs:
            self.token=None


class ReceiptPolicyTests(unittest.TestCase):
    def test_never_admit_unintegrated_input_and_exact_token(self):
        w=Witness(1,2,3,4,5,6,7,8,9,10)
        blocked=ReceiptOracle()
        self.assertFalse(blocked.observe(w))
        self.assertFalse(blocked.apply(w,1))
        self.assertEqual(blocked.refs,0)
        hypothetical=ReceiptOracle(input_ready=True)
        self.assertTrue(hypothetical.observe(w))
        for name in w.__dataclass_fields__:
            bad=Witness(**{**w.__dict__,name:getattr(w,name)+1})
            self.assertFalse(hypothetical.apply(bad,1),name)
        self.assertFalse(hypothetical.apply(w,2))
        self.assertTrue(hypothetical.apply(w,1))
        self.assertFalse(hypothetical.apply(w,1))
        self.assertIsNone(hypothetical.present(w,1,71))
        self.assertTrue(hypothetical.commit(w,1,71))
        self.assertIsNone(hypothetical.present(w,1,70))
        self.assertEqual(hypothetical.present(w,1,71),"applied")
        self.assertEqual(hypothetical.refs,2)
        hypothetical.revoke()
        self.assertEqual(hypothetical.refs,2)
        self.assertIsNone(hypothetical.present(w,1,71))
        self.assertTrue(hypothetical.commit(w,1,72,restore=True))
        self.assertIsNone(hypothetical.present(w,1,71))
        self.assertEqual(hypothetical.present(w,1,72),"restored")
        self.assertEqual(hypothetical.refs,0)

    def test_hardware_present_and_restore_negative(self):
        w=Witness(1,2,3,4,5,6,7,8,9,10)
        for negative in ({"positive":False},{"hardware":False},{"zero_copy":True}):
            o=ReceiptOracle(input_ready=True)
            self.assertTrue(o.observe(w));self.assertTrue(o.apply(w,1))
            self.assertTrue(o.commit(w,1,10))
            self.assertIsNone(o.present(w,1,10,**negative))
            self.assertEqual(o.refs,2)
            self.assertTrue(o.commit(w,1,11,restore=True))
            self.assertIsNone(o.present(w,1,11,**negative))
            self.assertEqual(o.refs,2)
            self.assertTrue(o.commit(w,1,12,restore=True))
            self.assertEqual(o.present(w,1,12),"restored")
        for negative in ({"composite":False},{"success":False}):
            o=ReceiptOracle(input_ready=True)
            self.assertTrue(o.observe(w));self.assertTrue(o.apply(w,1))
            self.assertFalse(o.commit(w,1,10,**negative))
            self.assertIsNone(o.present(w,1,10))
            self.assertEqual(o.phase,"restore_build")


if __name__=="__main__":
    unittest.main()
