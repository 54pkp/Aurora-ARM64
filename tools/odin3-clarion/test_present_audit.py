#!/usr/bin/python3
"""Offline checks for the optional Clarion experiment. No compositor or DRM access."""
import contextlib
import importlib.util
import io
import os
from pathlib import Path
import re
from types import SimpleNamespace
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("clarion_probe", HERE / "fixture.py")
probe = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(probe)


def additions(name):
    diff = (HERE / (name + ".patch")).read_text("utf8")
    return "\n".join(line[1:] for line in diff.splitlines()
                     if line.startswith("+") and not line.startswith("+++ "))


class PanelLab(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.docker = re.sub(r" *\\\n\s*", " ", (HERE / "Dockerfile").read_text("utf8"))
        cls.audit = additions("present-audit")

    def test_opt_in_stack_and_feature(self):
        self.assertNotIn(b"\r", (HERE / "present-audit.patch").read_bytes())
        self.assertIn("ARG PANEL_LAB=false", self.docker)
        self.assertIn("true) for name in panel-orientation panel-edges scanout-audit present-audit;",
                      self.docker)
        self.assertIn("false) : ;; *) exit 1 ;; esac", self.docker)
        build = "cargo build --frozen -p clarion --bin clarion"
        self.assertIn('if [ "$PANEL_LAB" = true ]; then ' + build
                      + " --features odin-present-audit; else " + build + "; fi;", self.docker)
        self.assertNotIn("CLARION_ODIN_SCANOUT_AUDIT=", self.docker)
        self.assertNotIn("default = [", self.audit)
        self.assertIn('odin-present-audit = ["smithay/odin-present-audit"]', self.audit)
        self.assertIn("Tracker::new(enabled)", self.audit)
        self.assertIn("if self.stream == 0", self.audit)
        self.assertIn("self.attempt >= ATTEMPTS", self.audit)

    def test_exact_test_filters_match_the_added_rust_cases(self):
        def cases(name, prefix):
            names = re.findall(r"#\[test\]\s+fn (\w+)\(", additions(name))
            return [prefix + "::" + name for name in names]

        original = cases("panel-orientation", "utils::tests")
        original += cases("panel-edges", "input::odin_panel_edge_tests")
        extra = cases("present-audit", "backend::tty::odin_present::tests")
        self.assertEqual((len(original), len(extra)), (4, 3))
        groups = re.findall(r"cargo test --frozen -p clarion --lib --features odin-present-audit "
                            r"-- --exact ([\w: ]+)> /work/", self.docker)
        self.assertEqual(len(groups), 2)
        for selected, expected in zip(groups, (original, extra)):
            self.assertCountEqual(selected.split(), expected)
            self.assertIn(f"test result: ok. {len(expected)} passed; 0 failed; 0 ignored;", self.docker)

    def test_ticket_follows_the_frame_across_both_deferred_paths(self):
        self.assertEqual(self.audit.count("ticket: odin_ticket,"), 2)
        self.assertIn("pending.ticket,", self.audit)
        self.assertIn("let payload = (feedback, target, receipt);", self.audit)
        self.assertIn("surface.compositor.queue_frame(payload)", self.audit)
        self.assertIn("Ok(Some(payload)) => {", self.audit)
        self.assertIn("let (mut feedback, target_presentation_time, receipt) = payload;", self.audit)
        self.assertIn("if let Some((receipt, wp_seq)) = observed", self.audit)
        self.assertIn("surface.compositor.odin_primary_snapshot(true)?", self.audit)
        self.assertIn("surface.compositor.odin_primary_snapshot(false)", self.audit)
        self.assertIn("current != Some(primary) || ticket.element != primary.wayland", self.audit)
        self.assertIn("else if primary.skipped", self.audit)
        self.assertIn("event.time.is_zero()", self.audit)
        self.assertIn("event.time <= queue_redraw || event.time > now", self.audit)

    def test_no_new_device_operations_or_timing_sources(self):
        for call in ("get_monotonic_time(", "Instant::now(", ".atomic_commit(", "unsafe {",
                     "std::fs::", "sleep(", "poll(", ".submit()?", ".frame_submitted()",
                     ".set_gamma(", ".reset_state(", ".throttle("):
            self.assertNotIn(call, self.audit)


class NestedEvidence(unittest.TestCase):
    def test_nested_env_and_backend_are_independent_of_kms(self):
        key = "CLARION_ODIN_SCANOUT_AUDIT"
        with patch.dict(os.environ, {key: "1"}):
            self.assertNotIn(key, probe.base_env())
            self.assertNotIn(key, probe.aurora_env("wayland-1"))
        fake = b"odin-scanout-plan\nodin-scanout-flip wayland=true geometry=landscape270\n"
        self.assertEqual(probe.evidence(fake, "vulkan"), "unknown")
        self.assertFalse(probe.initial()["physical"])

    def test_only_real_probe_events_can_complete_the_nested_trial(self):
        # Use only in-memory streams. Valid-looking diagnostic lines cannot satisfy
        # a missing application presentation or change the physical evidence flag.
        class Log(io.BytesIO):
            def fileno(self):
                return 1

        @contextlib.contextmanager
        def audit(info, *logs):
            yield
            info["privacy"] = dict.fromkeys(probe.COUNTS, 0)
            info["privacy"]["log_files"] = len(logs)

        def simulate(check, info, logs):
            info.update(renderer="vulkan", host_ready=True, clarion_ready=True, host_window=True,
                        native_wayland=True, client_in_clarion=True, steps=77, presented=72,
                        released=5, routes=5, layer_opens=5,
                        focus=dict(initial=True, exclusive_unfocused=72, restored=5, final=True))
            logs["vulkan"].write(b"odin-scanout-flip wayland=true geometry=landscape270\n")
            logs["app"].write(b"aurora-layer-ui: step 123\n" * 77)
            logs["app"].write(b"aurora-layer-release: unmap 123\naurora-layer-release: destroy 124\n" * 5)
            logs["app"].write(b"aurora-layer-present: step 123\n" * count)

        check = SimpleNamespace(PORT=probe.RUN / "aurora-menu-probe", RUN=probe.RUN,
                                APP=probe.APP.parent, audit_private_home=audit,
                                read=lambda log: log.getvalue())
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(probe, "nested_trial", side_effect=simulate))
            stack.enter_context(patch.object(probe.tempfile, "TemporaryFile", side_effect=lambda **kw: Log()))
            stack.enter_context(patch.object(probe.os, "fstat", return_value=SimpleNamespace(st_size=42)))
            for count in (71, 72):
                report = probe.initial()
                if count == 71:
                    with self.assertRaisesRegex(probe.Stop, "^incomplete-replay$"):
                        probe.run(check, report)
                else:
                    probe.run(check, report)
                self.assertEqual(report["ok"], count == 72)
                self.assertIs(report["physical"], False)


if __name__ == "__main__":
    unittest.main()
