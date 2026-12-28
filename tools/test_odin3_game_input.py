"""Offline private input protocol fixtures and source invariants.

No compositor, socket, device or game is opened. This is not a runtime or
C compilation test; CI applies the exact pinned patch and compiles Sway.
"""
from dataclasses import dataclass, replace
from pathlib import Path
import unittest
import xml.etree.ElementTree as ET


ROOT = Path(__file__).resolve().parents[1]
EXP = ROOT / "packaging/odin3/experiments"


@dataclass(frozen=True)
class World:
    owner: tuple = (10, 3)
    game: tuple = (20, 7)
    app: int = 123
    instance: str = "login8:launch9:pid7"
    seat: int = 1
    keyboard: str = "game-root"
    pointer: str = "game-root"
    relative: tuple = ("game-pointer",)
    output: int = 1
    visible_games: int = 1
    hidden_owner: bool = True
    foreign: bool = False
    covered: bool = False
    locked: bool = False
    native: bool = True
    grabbed: bool = False
    scope: bool = True
    authenticated: bool = True
    alive: bool = True

    def candidate(self):
        if (not self.authenticated or not self.alive or not self.scope
                or not self.native or self.grabbed or self.locked or self.covered
                or self.foreign or self.visible_games != 1 or not self.hidden_owner
                or self.keyboard != "game-root" or self.pointer != self.keyboard
                or not self.seat or not self.output or len(self.relative) != 1
                or self.relative[0] != "game-pointer"):
            return None
        return (self.owner, self.game, self.app, self.instance, self.seat,
                self.output, self.keyboard, self.relative[0])


class Lease:
    """Nonexecuting reference model of the request/commit race contract."""

    def __init__(self):
        self.counter = self.serial = self.epoch = self.seq = 0
        self.seen = None
        self.bound = None
        self.events = []

    def revoke(self):
        old = self.epoch
        self.epoch = self.seq = 0
        self.bound = self.seen = None
        if old:
            self.events.append(("revoked", old))

    def fresh(self, now):
        return self.seen is not None and now is not None and 0 <= now - self.seen < 100

    def observe(self, w, now):
        key = w.candidate()
        if not key or now is None:
            self.revoke()
            return None
        if key != self.bound or not self.fresh(now):
            self.revoke()
            self.counter += 1
            self.epoch = self.counter
            self.bound = key
        self.serial += 1
        self.seen = now
        self.events.append(("focus", self.epoch, self.serial, key))
        return self.epoch

    def move(self, epoch, seq, dx, dy, before, commit, now):
        delivered = False
        if self.epoch and epoch == self.epoch and seq == self.seq + 1:
            self.seq = seq
            if (not self.fresh(now) or before.candidate() != self.bound
                    or commit.candidate() != self.bound):
                self.revoke()
            elif -2048 <= dx <= 2048 and -2048 <= dy <= 2048 and (dx or dy):
                self.events.append(("relative", self.bound[-1], epoch, seq, dx, dy))
                delivered = True
        self.events.append(("ack", epoch, seq, delivered))
        return delivered


class OfflineFixture(unittest.TestCase):
    def setUp(self):
        self.game = World()
        self.lease = Lease()
        self.epoch = self.lease.observe(self.game, 10)

    def test_fresh_observe_keeps_epoch_but_not_serial(self):
        self.assertEqual(self.epoch, self.lease.observe(self.game, 35))
        self.assertEqual(2, self.lease.serial)

    def test_exact_target_receipt_follows_dispatch(self):
        self.assertTrue(self.lease.move(self.epoch, 1, 8, -7, self.game, self.game, 20))
        self.assertEqual(("relative", "game-pointer", self.epoch, 1, 8, -7),
                         self.lease.events[-2])
        self.assertEqual(("ack", self.epoch, 1, True), self.lease.events[-1])

    def test_all_negative_scopes_no_wrong_delivery(self):
        for changes in (
            dict(visible_games=2), dict(foreign=True), dict(covered=True),
            dict(locked=True), dict(native=False), dict(grabbed=True),
            dict(scope=False), dict(authenticated=False), dict(alive=False),
            dict(keyboard="menu"), dict(pointer="other-window"),
            dict(seat=2), dict(output=2), dict(hidden_owner=False),
            dict(relative=()), dict(relative=("game-pointer", "second")),
            dict(relative=("other-pointer",)), dict(game=(20, 8)),
            dict(owner=(10, 9)), dict(instance="new-launch"),
        ):
            with self.subTest(changes=changes):
                lease = Lease()
                epoch = lease.observe(self.game, 10)
                changed = replace(self.game, **changes)
                # Loss can occur between arrival and commit in the same frame.
                self.assertFalse(lease.move(epoch, 1, 8, 8, self.game, changed, 20))
                self.assertFalse(any(ev[0] == "relative" for ev in lease.events))
                self.assertEqual(("revoked", epoch), lease.events[-2])
                self.assertEqual(("ack", epoch, 1, False), lease.events[-1])

    def test_bad_sequences_and_delayed_previous_epoch(self):
        self.assertFalse(self.lease.move(self.epoch, 2, 8, 8, self.game, self.game, 20))
        self.assertTrue(self.lease.move(self.epoch, 1, 8, 8, self.game, self.game, 20))
        self.assertFalse(self.lease.move(self.epoch, 1, 8, 8, self.game, self.game, 21))
        self.lease.revoke()
        new = self.lease.observe(self.game, 24)
        self.assertNotEqual(self.epoch, new)
        self.assertFalse(self.lease.move(self.epoch, 2, 8, 8, self.game, self.game, 25))

    def test_expiry_and_clock_loss(self):
        for now in (None, 9, 110, 111):
            lease = Lease()
            epoch = lease.observe(self.game, 10)
            self.assertFalse(lease.move(epoch, 1, 8, 8, self.game, self.game, now))
            self.assertEqual(0, lease.epoch)

    def test_bound_and_zero_delta_fail_without_dispatch(self):
        for seq, delta in enumerate(((2049, 0), (0, -2049), (0, 0)), 1):
            self.assertFalse(self.lease.move(self.epoch, seq, *delta,
                                             self.game, self.game, 20))
        self.assertFalse(any(ev[0] == "relative" for ev in self.lease.events))

    def test_loss_reobserve_not_replay(self):
        self.assertIsNone(self.lease.observe(replace(self.game, covered=True), 20))
        new = self.lease.observe(self.game, 30)
        self.assertGreater(new, self.epoch)
        self.assertFalse(self.lease.move(self.epoch, 1, 8, 8, self.game, self.game, 31))

    def test_disjoint_two_owners_and_surface_pointer(self):
        new = replace(self.game, owner=(11, 4), game=(21, 8), instance="new-launch")
        epoch2 = self.lease.observe(new, 20)
        self.assertNotEqual(epoch2, self.epoch)
        self.assertFalse(self.lease.move(self.epoch, 1, 8, 8, self.game, new, 21))
        self.assertFalse(self.lease.move(epoch2, 1, 8, 8, self.game, new, 21))


class SourceContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.patch = (EXP / "sway-1.12-game-input.patch").read_text(encoding="utf-8")
        section = cls.patch.split("diff --git a/sway/game_input.c b/sway/game_input.c\n", 1)[1]
        section = section.split("diff --git ", 1)[0]
        cls.c = "\n".join(line[1:] for line in section.splitlines()
                          if line.startswith("+") and not line.startswith("+++"))

    def test_wire_schema_exact(self):
        interface, = ET.parse(EXP / "aurora-game-input-v1.xml").getroot().findall("interface")
        self.assertEqual(("aurora_game_input_v1", "1"), (interface.get("name"), interface.get("version")))
        def schema(tag):
            return {node.get("name"): [(a.get("name"), a.get("type"))
                                      for a in node.findall("arg")]
                    for node in interface.findall(tag)}
        self.assertEqual({
            "destroy": [], "observe": [("app_id", "uint"), ("game_pid", "uint"),
                                         ("launch_instance", "string")],
            "move": [("epoch", "uint"), ("seq", "uint"), ("dx", "int"), ("dy", "int")],
            "release": [("epoch", "uint")],
        }, schema("request"))
        self.assertEqual({
            "focus": [("epoch", "uint"), ("surface", "uint"), ("seat", "uint"),
                      ("serial", "uint"), ("launch_instance", "string")],
            "revoked": [("epoch", "uint")], "ack": [("epoch", "uint"),
                       ("seq", "uint"), ("delivered", "uint")], "unavailable": [],
        }, schema("event"))

    def test_identity_and_focus_gates_are_in_extracted_c(self):
        for gate in ("odin_menu_trusted(client)", "wlr_security_context_manager_v1_lookup_client",
                     "SYS_pidfd_open", "live(in->owner_fd)", "live(in->game_fd)", "scope_matches(in)",
                     "keyboard_state.focused_surface != in->surface",
                     "pointer_state.focused_surface != in->surface",
                     "keyboard_state.focused_client != client", "p->seat != seat",
                     "wlr_seat_client_from_pointer_resource", "p->pointer_resource",
                     "if (candidate) return NULL", "server.session_lock.lock",
                     "odin_menu_shields(seat)", "views.game != 1", "views.other",
                     "count == 1", "wlr_seat_pointer_has_grab",
                     "ws->output->current.active_workspace != ws", "ws->output != in->output",
                     "in->output->node.events.destroy"):
            self.assertIn(gate, self.c)
        for forbidden in ("wlr_relative_pointer_manager_v1_send_relative_motion(",
                          "wlr_cursor_move(", "wlr_cursor_warp(", "wlr_seat_pointer_notify_motion(",
                          "uinput", "virtual_pointer_v1_create"):
            self.assertNotIn(forbidden, self.c)

    def test_commit_and_ack_order(self):
        move = self.c.split("static void move(", 1)[1].split("static void release(", 1)[0]
        self.assertEqual(1, move.count("zwp_relative_pointer_v1_send_relative_motion("))
        send = move.index("zwp_relative_pointer_v1_send_relative_motion(target->resource")
        self.assertLess(move.index("seq != in->seq + 1"), send)
        self.assertLess(move.rindex("eligible(in)"), send)
        self.assertLess(move.rindex("exact_pointer(in)"), send)
        self.assertLess(move.rindex("fresh(in, now)"), send)
        self.assertLess(send, move.index("delivered = 1"))
        self.assertLess(move.index("delivered = 1"), move.index("aurora_game_input_v1_send_ack"))

    def test_revoke_before_notify_and_loss_listener(self):
        self.assertEqual(self.c.count("static void game_input_revoke_lease("), 1)
        self.assertNotRegex(self.c, r"\brevoke\s*\(")
        self.assertIn("void odin_game_input_revoke(void) { game_input_revoke_lease(active, true); }", self.c)
        revoke = self.c.split("static void game_input_revoke_lease(", 1)[1].split("void odin_game_input_revoke", 1)[0]
        self.assertLess(revoke.index("in->epoch = 0"), revoke.index("send_revoked"))
        for event in ("keyboard_state.events.focus_change", "pointer_state.events.focus_change",
                      "surface->events.unmap", "surface->events.destroy", "pointer->events.destroy",
                      "seat->wlr_seat->events.destroy"):
            self.assertIn(event, self.c)
        for path in ("sway/desktop/layer_shell.c", "sway/lock.c", "sway/tree/view.c",
                     "sway/desktop/xdg_shell.c", "sway/desktop/transaction.c",
                     "sway/desktop/output.c"):
            self.assertIn("diff --git a/" + path, self.patch)

    def test_ci_does_not_weaken_prior_pins_or_fuzz_gate(self):
        ci = (ROOT / ".github/workflows/odin3-rotation.yml").read_text(encoding="utf-8")
        self.assertIn("ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676", ci)
        self.assertIn("972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343", ci)
        self.assertLess(ci.index('tee capture-apply.log'), ci.index('tee input-apply.log'))
        self.assertLess(ci.index('tee input-apply.log'), ci.index('meson setup sway-build'))
        self.assertIn('patch --batch --forward --fuzz=0 -p1 -d "sway-$SWAY_REV" < "$input_patch"', ci)
        self.assertIn("offset|fuzz|reversed|failed|skipping|saving rejects' input-apply.log", ci)
        self.assertIn("runtime_input_test=NOT_RUN_BY_BUILD", ci)


if __name__ == "__main__":
    unittest.main()
