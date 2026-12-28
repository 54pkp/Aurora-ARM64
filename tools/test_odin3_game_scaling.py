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
        self.assertEqual(("aurora_game_scaling_v1","1"),(i.attrib["name"],i.attrib["version"]))
        expected={
            "destroy":[], "observe":["app_id","game_pid","launch_instance"],
            "apply":["epoch","output_generation","seq","mode"], "release":["epoch"],
            "ready":["epoch","output_generation","app_id","game_pid","launch_instance","source_width","source_height","target_width","target_height"],
            "result":["epoch","output_generation","seq","mode","status","src_x","src_y","src_width","src_height","dst_x","dst_y","dst_width","dst_height","commit"],
            "revoked":["epoch","reason"],"unavailable":["reason"]}
        self.assertEqual(expected,{e.attrib["name"]:[a.attrib["name"] for a in e.findall("arg")] for e in i if e.tag in ("request","event")})
        self.assertEqual([0,1,2,3,4],[int(e.attrib["value"]) for e in i.find("enum[@name='mode']")])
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
    def test_scaling_translation_unit_dependencies(self):
        # Inspect the real C added by the patch, not a parallel reference stub.
        p = PATCH.read_text(encoding="utf8")
        section = p.split("+++ b/sway/game_scaling.c\n", 1)[1].split("\ndiff --git ", 1)[0]
        header, body = section.split("\n", 1)
        hunk = re.fullmatch(r"@@ -0,0 \+1,(\d+) @@", header)
        self.assertIsNotNone(hunk)
        additions = body.splitlines()
        self.assertEqual(int(hunk[1]), len(additions))
        self.assertTrue(all(line.startswith("+") for line in additions))
        source = "\n".join(line[1:] for line in additions)
        fields = source.split("struct scaling {\n", 1)[1].split("\n};", 1)[0]
        with self.subTest("app identity declared in the lease"):
            declarations = re.findall(r"^\s*uint32_t ([^;]+);", fields, re.MULTILINE)
            self.assertTrue(any("app" in names.split(", ") for names in declarations))
            self.assertTrue("in->app = app;" in source, "observe must retain the app id")
        with self.subTest("libc revoke is not shadowed"):
            self.assertIsNone(re.search(r"\brevoke\s*\(", source))
            self.assertTrue("scaling_revoke_lease(active, SCOPE_LOST, true);" in source)
        with self.subTest("cursor member access has its complete type"):
            self.assertTrue("#include <wlr/types/wlr_cursor.h>" in source.splitlines(), "cursor type is incomplete")
            self.assertTrue("in->seat->cursor->cursor->x" in source)
            self.assertTrue("in->seat->cursor->cursor->y" in source)

    def test_packaging(self):
        y=(ROOT/".github/workflows/odin3-rotation.yml").read_text(encoding="utf8")
        self.assertLess(y.index('input-apply.log'),y.index('scaling-apply.log'))
        self.assertIn("python3 -B tools/test_odin3_game_scaling.py",y)
        self.assertIn('runtime_scaling_test=NOT_RUN_BY_BUILD',y)
        self.assertIn('Odin3-Sway-Rotation-Lab.game-scaling.txt',y)

if __name__ == "__main__":
    unittest.main()
