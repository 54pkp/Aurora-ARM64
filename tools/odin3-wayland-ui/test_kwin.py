"""Only synthetic guest records. No host devices or application sessions."""
import contextlib
import io
import json
from pathlib import Path
import runpy
from types import SimpleNamespace
import unittest
from unittest.mock import patch

mod = runpy.run_path(str(Path(__file__).with_name("kwin_run.py")))
guest = runpy.run_path(str(Path(__file__).with_name("kwin_guest.py")))
# The ARM workflow runs these parser tests before installing guest dependencies.
with patch.dict("sys.modules", PIL=SimpleNamespace(Image=None)):
    ui = runpy.run_path(str(Path(__file__).with_name("check.py")))
NS = 1_000_000_000


def frame(kind, label, second):
    return f"aurora-layer-{kind}: {label} {second * NS}\n".encode()


class Progress(unittest.TestCase):
    def test_startup_and_focus_failures_are_not_guessed_from_log_text(self):
        for reason, expected in [("application stopped", ["process-ended"]),
                                 ("transition did not arrive", ["timeout"]),
                                 ("focus transition timed out", ["timeout"]),
                                 ("invalid TCG route markers", ["invalid-tcg"]),
                                 ("private path: timeout", [])]:
            tags = guest["failure_reason"]({}, RuntimeError(reason))
            self.assertEqual(tags, expected)
            self.assertEqual(mod["failure_tags"](dict(stage="ready", hints=tags)), ["ready"] + expected)

    def test_confirmation_cannot_use_future_timestamps(self):
        for label in ("lang-saved", "closed"):
            first = frame("ui", label, 2)
            end = (frame("release", "unmap", 3) + frame("release", "destroy", 4)
                   if label == "closed" else frame("present", label, 4))
            with self.assertRaisesRegex(RuntimeError, "future menu evidence"):
                ui["confirmed"](first + end, label, NS, until=3 * NS)
            self.assertTrue(ui["confirmed"](first + end, label, NS, until=4 * NS))

    def test_mapping_belongs_to_its_route(self):
        collect = guest["collect_tcg"]
        mapped = b"aurora-layer-tcg: mapped 4000\n"
        key = b"aurora-layer-tcg: key 1150\n"
        maps, keys = [], []
        collect(mapped + key, maps, keys)
        for bad in (mapped * 2, key + mapped, key, mapped + key[:-2] + b"x\n"):
            with self.assertRaises(RuntimeError):
                collect(bad, maps, keys)
        self.assertEqual((maps, keys), ([4000], [1150]))

    def test_quiet_steps_skip_rescans_without_extending_deadlines(self):
        raw = frame("ui", "ime-moving", 2) + frame("present", "ime-moving", 10)
        tail = bytearray(raw)
        reads = []
        clock = SimpleNamespace(monotonic_ns=lambda: now * NS)
        def pread(fd, length, at):
            reads.append(length)
            return bytes(tail[:length])
        fake = SimpleNamespace(fstat=lambda fd: SimpleNamespace(st_size=len(tail)), pread=pread)
        def poll(ready, timeout, *processes):
            nonlocal now
            for now in (11, 20, 50, 89):
                self.assertFalse(ready())
            now = 90
            ready()
        now, info = 1, {}
        fn = guest["wait_step"]
        with patch.dict(fn.__globals__, os=fake, time=clock):
            with self.assertRaisesRegex(RuntimeError, "timed out"):
                fn(dict(ui, wait=poll), 3, 0, NS, "ime-word", True, info, None, None)
            self.assertEqual(reads, [len(raw)])
            self.assertEqual(info["_step"]["quiet_ms"], 80000)
            self.assertEqual(info["_timeout"], "move-idle")
            tail.extend(bytes(2**18))
            with self.assertRaisesRegex(RuntimeError, "incomplete step log"):
                fn(dict(ui, wait=poll), 3, 0, NS, "ime-word", True, info, None, None)
            self.assertEqual(info["_timeout"], "step-log-limit")

    def test_outer_timeout_progress_is_ordered_but_never_a_pass(self):
        for route, steps in ui["ROUTES"].items():
            self.assertEqual(mod["WAITS"][route], [target for _, target in steps])
        rows = mod["Results"]()
        log = io.StringIO()
        with contextlib.redirect_stdout(log):
            for name, data in mod["EXPECTED"]:
                if name == "waiting" and data["stage"] == "languages/lang-saved":
                    break
                row = name if data is None else name + " " + json.dumps(data)
                rows.accept(b"AURORA-VM " + row.encode() + b"\n")
            with self.assertRaises(ValueError):
                rows.accept(b'AURORA-VM languages {"steps":36}\n')
        self.assertIn("languages/lang-info host_elapsed_ms", log.getvalue())
        self.assertFalse(rows.finished() or rows.success)

    def test_superseded_language_and_intermediate_frames(self):
        confirmed = ui["confirmed"]
        raw = frame("ui", "lang-ja", 2) + frame("ui", "lang-en", 3)
        raw += frame("present", "lang-ja", 4)
        self.assertFalse(confirmed(raw, "lang-ja", NS))
        raw += frame("ui", "lang-ja", 5) + frame("present", "lang-ja", 6)
        self.assertTrue(confirmed(raw, "lang-ja", NS))
        raw = frame("ui", "ime-moving", 2) + frame("ui", "ime-word", 3)
        raw += frame("present", "ime-moving", 4)
        self.assertFalse(confirmed(raw, "ime-word", NS))
        self.assertTrue(confirmed(raw + frame("present", "ime-word", 5), "ime-word", NS))
        raw = frame("ui", "closed", 2) + frame("release", "unmap", 3)
        raw += frame("ui", "guide", 4) + frame("release", "destroy", 5)
        self.assertFalse(confirmed(raw, "closed", NS))

    def test_missing_transition_diagnostics(self):
        def reason(label, raw, now=90):
            _, counts = guest["step_evidence"](ui["EVENT"], raw, label, NS, now * NS, True)
            tag = guest["timeout_hint"](label, counts)
            self.assertIn(tag, mod["FAILURE_TAGS"])
            return tag

        moving = frame("ui", "ime-moving", 2) + frame("present", "ime-moving", 5)
        self.assertEqual(reason("ime-word", moving), "move-idle")
        self.assertEqual(reason("ime-word", moving, 482), "move-cap")
        self.assertEqual(reason("lang-ja", b""), "no-target-ui")
        self.assertEqual(reason("lang-ja", frame("ui", "lang-ja", 2)), "no-presentation")
        close = frame("ui", "closed", 3)
        self.assertEqual(reason("closed", close), "no-unmap")
        self.assertEqual(reason("closed", close + frame("release", "unmap", 4)), "no-destroy")

    def test_spacing_after_confirmed_frame(self):
        delay = guest["settle_seconds"]
        self.assertEqual(delay("lang-ja", 30_000_000), 0.09)
        self.assertEqual(delay("ime-choice", NS), 0)
        self.assertEqual(delay("closed", NS), 0.36)

    def evidence(self, raw, now, navigation=True):
        return guest["step_evidence"](ui["EVENT"], raw, "ime-word", NS, now * NS, navigation)

    def test_multiframe_progress_is_not_a_pass(self):
        raw = frame("ui", "ime-moving", 2)
        for i in range(10, 160, 10):
            raw += frame("present", "ime-moving", i)
        deadline, counts = self.evidence(raw, 155)
        self.assertEqual((deadline, counts["move_present"], counts["quiet_ms"]), (230*NS, 15, 5000))
        self.assertFalse(ui["confirmed"](raw, "ime-word", NS))
        raw += frame("ui", "ime-word", 158)
        self.assertFalse(ui["confirmed"](raw, "ime-word", NS))
        raw += frame("present", "ime-word", 160)
        self.assertTrue(ui["confirmed"](raw, "ime-word", NS))
        self.assertEqual(self.evidence(raw, 161, False)[0], 81*NS)

    def test_stale_late_or_unrelated_events_cannot_renew(self):
        move = frame("ui", "ime-moving", 2)
        shown = frame("present", "ime-moving", 10)
        for raw in (move, shown + move, frame("ui", "ime-moving", 0) + shown,
                    move + frame("present", "ime-moving", 82), move + frame("present", "ime-moving", 150),
                    move + frame("present", "library", 21), move + frame("ui", "ime-word", 4) + shown,
                    move + shown[:-1]):
            self.assertEqual(self.evidence(raw, 90)[0], 81*NS)
        deadline, counts = self.evidence(move + shown*3 + frame("present","ime-moving",9), 95)
        self.assertEqual((deadline, counts["move_present"]), (90*NS, 1))

    def test_hard_limit_and_fixed_diagnostics(self):
        raw = frame("ui", "ime-moving", 2)
        raw += b"".join(frame("present", "ime-moving", at) for at in range(10, 470, 10))
        raw += b"aurora-layer-step: paint\naurora-layer-step: swap\naurora-layer-step: paint\n"
        deadline, counts = self.evidence(raw, 475)
        self.assertEqual(deadline, 481*NS)
        self.assertEqual((counts["step_paint"], counts["step_swap"], counts["target_ui"]), (2, 1, 0))
        self.assertTrue(all(type(value) is int for value in counts.values()))

    def test_private_guest_only_and_no_user_text_on_failure(self):
        with patch.dict(guest["exercise_tcg"].__globals__, check_boundary=lambda: False):
            with self.assertRaises(RuntimeError):
                guest["exercise_tcg"](ui, {}, {}, None, None, None)
        data = dict(stage="pinyin/ime-word", error="RuntimeError", hints=["timeout","not-public"],
                    diagnostics=dict(move_present=13,target_ui=False,step_swap="not-public"))
        out = io.StringIO()
        with self.assertRaises(ValueError), contextlib.redirect_stdout(out):
            mod["Results"]().accept(b"AURORA-VM failed " + json.dumps(data).encode() + b"\n")
        self.assertIn("pinyin/ime-word",out.getvalue())
        self.assertIn("'move_present': 13",out.getvalue())
        self.assertNotIn("not-public",out.getvalue())
        self.assertNotIn("target_ui",out.getvalue())
        self.assertEqual(mod["failure_tags"]({"stage":"private"}),["unknown"])
        for route, steps in ui["ROUTES"].items():
            for _, label in steps:
                stage = route + "/" + label
                self.assertEqual(mod["failure_tags"]({"stage":stage}),[stage])


class Test(unittest.TestCase):
    def check(self, changes=None, mode=None, focus=None, terminal=b"AURORA-VM complete\n"):
        rows = mod["Results"]()
        counts = dict(bytes=15, entries=3, profile_files=1, log_files=2, skipped=0, matched_files=0)
        result = dict(stage="complete", steps=77, presented=72, released=5, privacy=counts,
                      route_ms=dict.fromkeys(mod["ROUTES"], 42),
                      step_wait_ms={route: [42] + [0]*(len(steps)-1) for route, steps in ui["ROUTES"].items()},
                      tcg=dict(map_ms=[7500, 4000, 3200, 2150, 1000], key_count=30,
                               over_map=2, over_key=1, peak_key_ms=1030))
        for name, data in mod["EXPECTED"]:
            self.assertFalse(rows.success)
            if name == "result":
                data = result
                if changes:
                    changes(result)
            elif focus and name == "focus":
                data = dict(data, **focus)
            elif mode and name == "mode":
                data = dict(data, **mode)
            line = name if data is None else name + " " + json.dumps(data)
            with contextlib.redirect_stdout(io.StringIO()) as output:
                if name == "complete":
                    self.assertFalse(rows.finished() or rows.success)
                    rows.accept(terminal)
                else:
                    rows.accept(b"AURORA-VM " + line.encode() + b"\n")
            if name == "result":
                self.assertNotIn("result ", output.getvalue())
        self.assertTrue(rows.finished() and rows.success)
        return json.loads(output.getvalue().splitlines()[0].removeprefix("result "))

    def test_terminal_evidence(self):
        self.check(terminal=b"AURORA-VM complete\r\n")
        for invalid in (b"complete\n", b"AURORA-VM complete", b"AURORA-VM complete null\n",
                        b'AURORA-VM failed {"error":"A","error":"B"}\n'):
            with self.assertRaises(ValueError):
                self.check(terminal=invalid)
        with patch.dict(guest["main"].__globals__, check_boundary=lambda: False), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(guest["main"](), 1)

    def test_route_times(self):
        info = {}
        for route in [*ui["ROUTES"], "focus"]:
            if route != "focus":
                info.setdefault("step_wait_ms", {})[route] = [12] + [0]*(len(ui["ROUTES"][route])-1)
            ui["route_time"](info, route, 12_345_678)
        self.assertEqual(info["route_ms"], dict.fromkeys(mod["ROUTES"], 12))
        self.check(lambda d: d.update(info))
        for wrong in ({}, dict(info["route_ms"], focus=True), dict(info["route_ms"], pinyin=-1)):
            with self.assertRaises(ValueError):
                self.check(lambda d: d.update(route_ms=wrong))

    def test_language_save_reopen_and_clear_keep_separate_waits(self):
        info = {}
        record = ui["step_time"]
        total = 0
        steps = ui["ROUTES"]["languages"]
        with patch.dict(record.__globals__, time=SimpleNamespace(monotonic_ns=lambda: NS)):
            for i, _ in enumerate(steps, 1):
                total += record(info, "languages", NS - i*1_000_000 - 500_000)
        ui["route_time"](info, "languages", total)
        waits = info["step_wait_ms"]["languages"]
        self.assertEqual([n for n, (_, t) in zip(waits, steps) if t == "lang-selected"], [11, 29])
        def merge(d):
            d["step_wait_ms"].update(info["step_wait_ms"])
            d["route_ms"].update(info["route_ms"])
        self.check(merge)
        waits.pop()
        with self.assertRaises(ValueError):
            self.check(merge)

    def test_host_clock_separates_setup_from_guest_waits(self):
        ticks = iter(range(1000))
        fake = SimpleNamespace(monotonic_ns=lambda: 10**15 + next(ticks)*7_000_000)
        with patch.dict(mod["Results"].__init__.__globals__, time=fake):
            record = self.check()
        points = record["host_checkpoint_ms"]
        self.assertEqual(points["init"], 7)
        self.assertEqual(points["native"], 35)
        self.assertEqual(points["languages"] - points["pinyin"], 37*7)
        self.assertEqual(record["route_ms"]["languages"], 42)
        self.assertEqual(points["complete"], record["host_elapsed_ms"])

    def test_measured(self):
        record = self.check()
        self.assertEqual(record["mode"]["hz"], 120)
        self.assertEqual(record["focus"]["presented"], 2)
        self.assertEqual(record["privacy"]["matched_files"], 0)
        self.assertEqual(len(record["step_wait_ms"]["languages"]), 36)
        self.assertIs(type(record["host_elapsed_ms"]), int)
        self.assertNotIn("waiting", record)

    def test_missing_or_inconsistent_tcg_measurements(self):
        for change in (dict(map_ms=[12]), dict(over_map=0), dict(over_key=0),
                       dict(key_count=0), dict(peak_key_ms=999), dict(peak_key_ms=True)):
            with self.assertRaises(ValueError):
                self.check(changes=lambda d: d["tcg"].update(change))

    def test_focus_is_mandatory_and_exact(self):
        for change in (dict(initial=True), dict(mapped=False), dict(menu=True),
                       dict(returned=False), dict(presented=1), dict(presented=2.0),
                       dict(returned=1), dict(extra=1)):
            with self.assertRaises(ValueError):
                self.check(focus=change)
        rows = mod["Results"]()
        with contextlib.redirect_stdout(io.StringIO()):
            for name, data in mod["EXPECTED"]:
                if name == "focus":
                    break
                line = name if data is None else name + " " + json.dumps(data)
                rows.accept(b"AURORA-VM " + line.encode() + b"\n")
            with self.assertRaises(ValueError):
                rows.accept(b"AURORA-VM result {}\n")
        self.assertFalse(rows.success)

    def test_failures(self):
        for change in (lambda d: d.update(released=4), lambda d: d.update(presented=72.0),
                       lambda d: d["privacy"].update(skipped=1), lambda d: d.update(log="sample"),
                       lambda d: d["privacy"].update(matched_files=1)):
            with self.assertRaises(ValueError):
                self.check(changes=change)
        for mode in (dict(hz=60), dict(rotation=90), dict(width=1920)):
            with self.assertRaises(ValueError):
                self.check(mode=mode)
        with self.assertRaises(ValueError):
            mod["Results"]().accept(b"AURORA-VM native\n")


if __name__ == "__main__":
    unittest.main()
