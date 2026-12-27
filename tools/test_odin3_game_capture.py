"""Offline contract assertions. They do not run a compositor or capture pixels."""
from pathlib import Path
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
EXP = ROOT / "packaging/odin3/experiments"
XML = EXP / "aurora-game-capture-v1.xml"
PATCH = EXP / "sway-1.12-game-capture.patch"


def new_c():
    patch = PATCH.read_text(encoding="utf-8")
    text = patch.split("diff --git a/sway/game_capture.c", 1)[1]
    text = text.split("diff --git", 1)[0]
    return "\n".join(line[1:] for line in text.splitlines() if line.startswith("+") and not line.startswith("+++"))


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
        c = new_c()
        for required in ("odin_menu_trusted", "scope_matches(cap)", "pin_pid", "focused_surface != cap->surface",
                         "ws->current.fullscreen != con", "root_for_each_container", "wlr_xdg_surface_for_each_surface",
                         "wlr_buffer_get_shm", "wlr_buffer_get_dmabuf", "F_SEAL_WRITE", "O_RDONLY | O_CLOEXEC"):
            self.assertIn(required, c)
        for forbidden in ("wlr_output_read_pixels", "wlr_scene_output_commit", "wlr_screencopy"):
            self.assertNotIn(forbidden, c)
        commit = c.split("static void game_commit", 1)[1].split("static void probe_request", 1)[0]
        self.assertLess(commit.index("eligibility(cap)"), commit.index("!cap->approved"))
        self.assertLess(commit.index("!cap->approved"), commit.index("seal_frame(cap"))
        self.assertLess(commit.index("cap->surface->current.seq != current"), commit.index("send_frame"))
        revoke = c.split("static void capture_revoke(", 1)[1].split("void odin_capture_revoke_occluded", 1)[0]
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
