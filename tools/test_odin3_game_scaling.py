"""Offline reference geometry, lease and exact private protocol checks.

No compositor, device or compilation. C integration is checked by the pinned
rotation workflow; these cases do not imply a live runtime/presentation PASS.
"""
from pathlib import Path
import re
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
EXP = ROOT / "packaging/odin3/experiments"
PATCH = EXP / "sway-1.12-game-scaling.patch"

def geometry(sw, sh, tw, th, mode):
    if min(sw, sh, tw, th) <= 0 or max(sw, sh, tw, th) > 32768:
        return None
    cw, ch, dw, dh = sw, sh, tw, th
    narrow = tw * sh <= th * sw
    if mode == 1:
        n = min(tw // sw, th // sh)
        if not n:
            return None
        dw, dh = sw * n, sh * n
    elif mode == 2:
        if narrow: dh = tw * sh // sw
        else: dw = th * sw // sh
    elif mode == 4:
        if narrow: cw = tw * sh // th
        else: ch = th * sw // tw
    elif mode != 3:
        return None
    if min(cw,ch,dw,dh) < 1:
        return None
    return ((sw-cw)//2,(sh-ch)//2,cw,ch), ((tw-dw)//2,(th-dh)//2,dw,dh)

def inverse(src, dst, x, y):
    return (src[0]+(x-dst[0])*src[2]/dst[2],
            src[1]+(y-dst[1])*src[3]/dst[3])

class Scaling(unittest.TestCase):
    def test_16_9_to_4_3(self):
        self.assertEqual(((0,0,1920,1080),(0,120,1280,720)), geometry(1920,1080,1280,960,2))
        self.assertEqual(((240,0,1440,1080),(0,0,1280,960)), geometry(1920,1080,1280,960,4))
        self.assertEqual(((0,0,1920,1080),(0,0,1280,960)), geometry(1920,1080,1280,960,3))
        self.assertIsNone(geometry(1920,1080,1280,960,1))
    def test_integer(self):
        self.assertEqual(((0,0,320,180),(0,120,1280,720)), geometry(320,180,1280,960,1))
        self.assertIsNone(geometry(1281,720,1280,960,1))
    def test_rotated_output_and_portrait(self):
        self.assertEqual(((0,0,1920,1080),(0,656,1080,607)), geometry(1920,1080,1080,1920,2))
        src,dst=geometry(1920,1080,1080,1920,4)
        self.assertEqual((656,0,607,1080),src)
        self.assertEqual((0,0,1080,1920),dst)
    def test_inverse(self):
        for mode in (1,2,3,4):
            src,dst=geometry(640,360,1280,960,mode)
            self.assertEqual((src[0],src[1]),inverse(src,dst,dst[0],dst[1]))
            self.assertEqual((src[0]+src[2]/2,src[1]+src[3]/2),
                             inverse(src,dst,dst[0]+dst[2]/2,dst[1]+dst[3]/2))
    def test_invalid_extreme(self):
        self.assertIsNone(geometry(1,0,10,10,1))
        self.assertIsNone(geometry(32769,1,100,100,2))
        self.assertIsNone(geometry(32768,1,1,32768,2))
    def test_wire_exact(self):
        i=ET.parse(EXP/"aurora-game-scaling-v1.xml").find("interface")
        self.assertEqual(("aurora_game_scaling_v1","3"),(i.attrib["name"],i.attrib["version"]))
        expected={
            "destroy":[], "observe":["app_id","game_pid","launch_instance"],
            "apply":["epoch","output_generation","seq","mode"], "release":["epoch"],
            "ready":["epoch","output_generation","app_id","game_pid","launch_instance","source_width","source_height","target_width","target_height"],
            "result":["epoch","output_generation","seq","mode","status","src_x","src_y","src_width","src_height","dst_x","dst_y","dst_width","dst_height","commit"],
            "revoked":["epoch","reason"],"unavailable":["reason"],
            "set_limit":["epoch","output_generation","seq","width","height","allow_internal"],
            "limit_result":["epoch","output_generation","seq","status","width","height","commit"],
            "apply_filtered":["epoch","output_generation","seq","mode","filter"],
            "filtered_result":["epoch","output_generation","seq","mode","filter","status","configured_filter","sampled_filter","src_x","src_y","src_width","src_height","dst_x","dst_y","dst_width","dst_height","commit"]}
        self.assertEqual(expected,{e.attrib["name"]:[a.attrib["name"] for a in e.findall("arg")] for e in i if e.tag in ("request","event")})
        self.assertEqual([0,1,2,3,4],[int(e.attrib["value"]) for e in i.find("enum[@name='mode']")])
        # Request and event opcodes count independently. Compare all v1/v2
        # arguments by name, type and version, not just their field counts.
        for tag,names in (("request", ["destroy","observe","apply","release","set_limit","apply_filtered"]),
                          ("event", ["ready","result","revoked","unavailable","limit_result","filtered_result"])):
            messages=i.findall(tag)
            self.assertEqual(names,[m.attrib["name"] for m in messages])
            self.assertTrue(all("since" not in m.attrib for m in messages[:-2]))
            self.assertEqual("2",messages[-2].attrib["since"])
            self.assertEqual("3",messages[-1].attrib["since"])
            self.assertTrue(all(a.attrib["type"]=="uint" for a in messages[-2].findall("arg")))
            for message in messages:
                for arg in message.findall("arg"):
                    name=arg.attrib["name"]
                    kind=("string" if name=="launch_instance" else
                          "int" if name in ("src_x","src_y","dst_x","dst_y") else "uint")
                    self.assertEqual(kind,arg.attrib["type"],(message.attrib["name"],name))
        self.assertEqual("destructor",i.find("request[@name='destroy']").attrib["type"])
        self.assertEqual([("native","0"),("linear","1"),("nearest","2")],
                         [(e.attrib["name"],e.attrib["value"]) for e in i.find("enum[@name='filter']")])
        self.assertEqual([0,1],[int(e.attrib["value"]) for e in i.find("enum[@name='status']")])
    def test_scene_not_desktop(self):
        p=PATCH.read_text(encoding="utf8")
        for token in ("wlr_scene_subsurface_tree_set_clip","wlr_scene_buffer_set_dest_size","wlr_scene_node_set_position",
                      "wlr_scene_buffer_set_opaque_region","view_center_and_clip_surface","odin_scaling_layout_to_surface",
                      "odin_scaling_surface_to_layout","odin_scaling_delta","wlr_surface_point_accepts_input"):
            self.assertIn(token,p)
        self.assertNotIn("wlr_output_state_set_scale",p)
        self.assertNotIn("wlr_output_state_set_mode",p)
    def test_scope_lifetime_and_real_sample(self):
        p=PATCH.read_text(encoding="utf8")
        for token in ("scope_matches(in)","pin_pid(in->owner)","pin_pid(in->game)",
                      "root_buffer(in) == in->buffer","current.configure_serial","events.configure",
                      "events.output_sample","wl_event_loop_add_fd","odin_scaling_revoke",
                      "output_destroy","buffer_destroy","lost_unmap","lost_configure","geometry_same(in)",
                      "wlr_scene_node_coords","in->sample","output->wlr_output->commit_seq",
                      "odin_scaling_commit(output, true)","odin_scaling_commit(output, false)",
                      "scaling_revoke_lease(in, SCOPE_LOST, false)"):
            self.assertIn(token,p)
        self.assertNotIn("wlr_pointer_constraint_v1_send_deactivated",p)
    def game_scaling_c(self):
        patch=PATCH.read_text(encoding="utf8")
        path="diff --git a/sway/game_scaling.c b/sway/game_scaling.c\n"
        self.assertEqual(1,patch.count(path))
        hunk=patch.split(path,1)[1].split("\ndiff --git ",1)[0]
        source=hunk.split(" @@\n",1)[1].splitlines()
        self.assertTrue(source and all(line.startswith("+") for line in source))
        return "\n".join(line[1:] for line in source)

    def test_linux_game_scaling_does_not_shadow_libc_revoke(self):
        c=self.game_scaling_c()
        # _GNU_SOURCE exposes libc revoke(const char *) through unistd.h.
        self.assertIn("#include <unistd.h>",c)
        self.assertIsNone(re.search(r"\brevoke\s*\(",c),
                          "game_scaling.c must not bind libc's revoke identifier")
        self.assertIn("static void scaling_revoke_lease(struct scaling *in,",c)
        self.assertIn("scaling_revoke_lease(in, SCOPE_LOST, false);",c)

    def test_linux_game_scaling_includes_cursor_definition_directly(self):
        c=self.game_scaling_c()
        # sway/input/cursor.h alone leaves struct wlr_cursor incomplete.
        header="#include <wlr/types/wlr_cursor.h>"
        self.assertEqual(1,c.count(header))
        for axis in ("x","y"):
            self.assertLess(c.index(header),c.index("in->seat->cursor->cursor->"+axis))

    def test_limit_single_ticket_and_real_buffer(self):
        # Offline independent acceptance model: never conflate a configure,
        # an ACK, an observed buffer, and an accepted output commit.
        def result(cap, serial, ack, commit_serial, old_seq, seq, attached,
                   pixels, rotated, output_match, sampled, actual_commit):
            if not (serial and ack == serial == commit_serial and seq != old_seq and
                    attached and output_match and sampled and actual_commit):
                return None
            w,h=pixels[::-1] if rotated else pixels
            if min(w,h)<=0 or w>cap[0] or h>cap[1]:
                return None
            return (w,h,actual_commit)
        valid=dict(cap=(1280,720),serial=33,ack=33,commit_serial=33,old_seq=8,
                   seq=9,attached=True,pixels=(1280,720),rotated=False,
                   output_match=True,sampled=True,actual_commit=44)
        self.assertEqual((1280,720,44),result(**valid))
        for k,v in (("ack",32),("commit_serial",34),("seq",8),("attached",False),
                    ("output_match",False),("sampled",False),("actual_commit",0),
                    ("pixels",(1920,1080))):
            self.assertIsNone(result(**dict(valid,**{k:v})),k)
        self.assertEqual((1280,720,44),result(**dict(valid,pixels=(720,1280),rotated=True)))
        # A 2x buffer over a cap is rejected even when its logical size fits.
        self.assertIsNone(result(**dict(valid,pixels=(2560,1440))))
        self.assertEqual((1200,680,44),result(**dict(valid,pixels=(1200,680))))
    def test_limit_rejects_retained_texture_after_failed_import(self):
        def imported_ok(attachment, actual_source, previous, current, scene, texture):
            return (texture and scene==current and
                    (attachment is None or
                     (attachment==actual_source and previous!=current)))
        # New DMA-BUF import, then successful in-place damage update.
        self.assertTrue(imported_ok(12,12,100,101,101,True))
        self.assertTrue(imported_ok(None,12,101,101,101,True))
        # wlroots can retain an old texture on upload failure, including
        # the same source with equal dimensions. Neither proves new pixels.
        self.assertFalse(imported_ok(13,12,101,101,101,True))
        self.assertFalse(imported_ok(12,12,101,101,101,True))
        self.assertFalse(imported_ok(13,13,101,102,101,True))
        self.assertFalse(imported_ok(13,13,101,102,102,False))
    def test_limit_lease_revoke_and_one_sequence(self):
        # Independent reference for shared v1/v2 ticket and rollback semantics.
        native=(1920,1080)
        class Lease:
            def __init__(self):
                self.seq=0
                self.pending=False
                self.current=native
                self.alive=True
            def request(self, epoch, generation, seq, pixels, scale, allowed):
                if (not self.alive or (epoch,generation)!=(3,9) or
                        seq!=self.seq+1 or not allowed):
                    return False
                if self.pending:
                    self.revoke()
                    return False
                self.seq=seq
                self.pending=True
                self.current=(min(native[0],pixels[0]//scale),
                              min(native[1],pixels[1]//scale)) if pixels!=(0,0) else native
                return True
            def receipt(self):
                self.pending=False
            def revoke(self):
                self.pending=False
                self.current=native
                self.alive=False
        l=Lease()
        self.assertFalse(l.request(2,9,1,(1280,720),2,True))
        self.assertFalse(l.request(3,8,1,(1280,720),2,True))
        self.assertFalse(l.request(3,9,1,(1280,720),2,False))
        self.assertTrue(l.request(3,9,1,(1280,720),2,True))
        self.assertEqual((640,360),l.current)
        self.assertFalse(l.request(3,9,1,(640,480),1,True)) # duplicate
        self.assertTrue(l.pending)
        self.assertFalse(l.request(3,9,3,(640,480),1,True)) # out of order
        l.receipt()
        self.assertTrue(l.request(3,9,2,(0,0),1,True))
        self.assertEqual(native,l.current)
        l.receipt()
        self.assertTrue(l.request(3,9,3,(960,540),1,True))
        l.revoke() # timeout, ownership change or bad output restores native
        self.assertEqual(native,l.current)
        self.assertFalse(l.request(3,9,4,(960,540),1,True))
    def test_limit_configure_and_revoke_source_contract(self):
        p=PATCH.read_text(encoding="utf8")
        for token in ("seq != in->seq + 1","in->pending || in->limit_pending",
                      "wlr_xdg_toplevel_set_size(top, logical_w, logical_h)",
                      "events.ack_configure","cfg->serial == in->limit_serial",
                      "xdg->current.configure_serial != in->limit_serial",
                      "s->seq == in->limit_before_seq","WLR_SURFACE_STATE_BUFFER",
                      "s->buffer->width != s->buffer_width",
                      "imported->source != s->buffer","(uintptr_t)imported == previous",
                      "in->buffer->buffer != &imported->base",
                      "(uintptr_t)imported != in->limit_accepted_import",
                      "whole_buffer_pixels(in, &w, &h)",
                      "w > in->limit_width || h > in->limit_height",
                      "event->output == in->output->scene_output",
                      "commit <= in->limit_output_commit",
                      "wlr_xdg_toplevel_set_size(top, in->limit_native_w, in->limit_native_h)",
                      "restore_limit(in)","width / (uint32_t)s->scale",
                      "wlr_output_is_drm(out)","wlr_drm_connector_get_id(out)",
                      "limit_connector(in) != in->limit_connector_id",
                      "top->base->role_resource","!top->parent",
                      "height / (uint32_t)s->scale",'.set_limit = set_limit'):
            self.assertIn(token,p)
        # The result follows fresh geometry and the accepted output commit.
        part=p[p.index("void odin_scaling_commit"):p.index("static void ready(struct scaling *in) {")]
        self.assertLess(part.index("ready(in)"),part.index("aurora_game_scaling_v1_send_limit_result"))
    def test_filtered_result_configured_is_not_sampled(self):
        # Independent model: report a selected scene texture filter only
        # after a same-lease, accepted commit with a fresh root sample.
        # No output pixel claim, including direct scanout or 1:1 rendering.
        def receipt(requested, native, scope, sample, direct, scaled, vulkan,
                    commit, previous, changed=False):
            if not (scope and sample and commit > previous) or changed:
                return None
            configured=requested or native
            if configured not in (1,2):
                return None
            sampled=configured if not direct and scaled and vulkan else 0
            return (configured,sampled,commit)
        good=dict(requested=2,native=1,scope=True,sample=True,direct=False,
                  scaled=True,vulkan=True,commit=12,previous=11)
        self.assertEqual((2,2,12),receipt(**good))
        self.assertEqual((1,1,12),receipt(**dict(good,requested=1)))
        self.assertEqual((1,1,12),receipt(**dict(good,requested=0)))
        for k,v in (("direct",True),("scaled",False),("vulkan",False)):
            self.assertEqual((2,0,12),receipt(**dict(good,**{k:v})))
        for k,v in (("scope",False),("sample",False),("commit",11),
                    ("commit",0),("changed",True),("requested",3)):
            self.assertIsNone(receipt(**dict(good,**{k:v})),k)

    def test_filter_shared_ticket_and_restore_only_owned_value(self):
        # One sequence covers original apply, v2 size and v3 filter.
        # The overlay exists only inside the same scene build.
        class Lease:
            def __init__(self):
                self.scope=(5,7)
                self.seq=0
                self.pending=None
                self.filter=0
                self.current=1
                self.before=None
                self.owned=None
            def request(self,scope,seq,kind,value=0):
                if scope != self.scope or seq != self.seq+1:
                    return False
                if self.pending:
                    self.revoke()
                    return False
                self.seq=seq
                if kind=="filtered" and value not in (0,1,2):
                    return False
                self.filter=value if kind=="filtered" else 0
                self.pending=kind
                return True
            def begin(self):
                self.before=self.current
                self.owned=self.filter or self.current
                self.current=self.owned
            def finish(self):
                if self.owned is None:
                    return True
                same=self.current==self.owned
                if same:
                    self.current=self.before
                self.before=self.owned=None
                return same
            def revoke(self):
                self.finish()
                self.pending=None
                self.scope=None
                self.filter=0
            def accepted(self):
                self.pending=None
        l=Lease()
        self.assertFalse(l.request((5,8),1,"filtered",2))
        self.assertTrue(l.request((5,7),1,"filtered",2))
        self.assertFalse(l.request((5,7),1,"size")) # replay
        l.begin()
        self.assertEqual(2,l.current)
        self.assertTrue(l.finish())
        self.assertEqual(1,l.current)
        l.accepted()
        self.assertTrue(l.request((5,7),2,"size"))
        self.assertEqual(0,l.filter)
        l.accepted()
        self.assertTrue(l.request((5,7),3,"filtered",1))
        l.accepted()
        self.assertTrue(l.request((5,7),4,"legacy"))
        self.assertEqual(0,l.filter)
        l.accepted()
        self.assertTrue(l.request((5,7),5,"filtered",2))
        l.begin()
        self.assertFalse(l.request((5,7),6,"size")) # busy revokes
        self.assertEqual(1,l.current)
        self.assertIsNone(l.scope)
        for reason in ("timeout","unmap","output change","owner loss"):
            l=Lease()
            self.assertTrue(l.request((5,7),1,"filtered",2))
            l.begin()
            l.revoke()
            self.assertEqual(1,l.current,reason)
            self.assertIsNone(l.scope)
        l=Lease()
        l.current=2 # native already nearest, restore would clobber external linear
        self.assertTrue(l.request((5,7),1,"filtered",2))
        l.begin()
        l.current=1 # legitimate concurrent replacement, no replay
        self.assertFalse(l.finish())
        l.revoke()
        self.assertEqual(1,l.current)

    def test_filtered_production_hooks_and_scope(self):
        p=PATCH.read_text(encoding="utf8")
        c=self.game_scaling_c()
        output=p.split("diff --git a/sway/desktop/output.c",1)[1].split("\ndiff --git ",1)[0]
        self.assertLess(output.index("output_configure_scene(output,"),
                        output.index("odin_scaling_prepare_filter(output)"))
        self.assertLess(output.index("odin_scaling_prepare_filter(output)"),
                        output.index("+\tbool built = wlr_scene_output_build_state"))
        self.assertLess(output.index("wlr_scene_output_build_state(output->scene_output, &pending, &opts);"),
                        output.index("odin_scaling_finish_filter(output)"))
        self.assertLess(output.index("odin_scaling_finish_filter(output)"),
                        output.index("if (!built || !filter_current)"))
        self.assertLess(output.index("odin_scaling_finish_filter(output)"),
                        output.index("wlr_output_commit_state(output->wlr_output, &pending)"))
        for token in ("mode, false, FILTER_NATIVE", "mode, true, filter",
                      "seq != in->seq + 1","in->pending || in->limit_pending",
                      "in->output->scale_filter != in->output_filter",
                      "root_buffer(in) == in->buffer", "geometry_same(in)",
                      "filter_build_epoch = in->epoch",
                      "in->generation == filter_build_generation",
                      "in->buffer->filter_mode != in->filter_installed",
                      "in->buffer->filter_mode = in->filter_previous",
                      "in->buffer->filter_mode = in->filter_installed",
                      "event->output == in->output->scene_output",
                      "!event->direct_scanout && scaled_texture_sample(in)",
                      "wlr_renderer_is_vk(output->renderer)", "scene->x != in->ox", "buffer->dst_width != in->dst.width",
                      "w != source.width || h != source.height",
                      "in->filter_configured != in->filter",
                      "apply_rejected(in->resource", "stop_filter(in);",
                      ".apply_filtered = apply_filtered",
                      "&aurora_game_scaling_v1_interface, 3, NULL, bind_scaling"):
            self.assertIn(token,c)
        # Only the original active root field is temporarily written;
        # no whole-output filter or direct-scanout control.
        self.assertNotRegex(c,r"(?:->scale_filter|->direct_scanout)\s*=(?!=)")
        self.assertEqual(2,c.count("in->buffer->filter_mode = "))
        part=c[c.index("static void scaling_revoke_lease"):c.index("void odin_scaling_revoke")]
        self.assertLess(part.index("stop_filter(in)"),part.index("in->buffer = NULL"))
        part=c[c.index("static void set_limit("):c.index("static void release(")]
        self.assertLess(part.index("stop_filter(in)"),part.index("wlr_xdg_toplevel_set_size(top, logical_w, logical_h)"))

    def test_packaging(self):
        y=(ROOT/".github/workflows/odin3-rotation.yml").read_text(encoding="utf8")
        self.assertLess(y.index('input-apply.log'),y.index('scaling-apply.log'))
        self.assertIn("python3 -B tools/test_odin3_game_scaling.py",y)
        self.assertIn('runtime_scaling_test=NOT_RUN_BY_BUILD',y)
        self.assertIn('Odin3-Sway-Rotation-Lab.game-scaling.txt',y)

if __name__ == "__main__":
    unittest.main()
