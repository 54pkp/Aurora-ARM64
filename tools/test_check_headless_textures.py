"""Regression fixtures for the independent headless texture lint.

No egui/GPU execution. CLI tests create only synthetic Git trees under TEMP.
Run with python -B tools/test_check_headless_textures.py.
"""
from __future__ import annotations

import contextlib
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import check_headless_textures as lint


FILE = "apps/desktop/src/fixture.rs"


def findings(body: str):
    return lint.scan_text(FILE, body)[0]


def codes(body: str):
    return [f.code for f in findings(body)]


class TextureLintTests(unittest.TestCase):
    def test_m28lh_saver_native_touch_wildcard_frame(self):
        # M28LH real drop panic: screen_saver fixture discarded the output.
        body = """fn touch() {
          let _ = ctx.run_ui(
            egui::RawInput { events, focused: true, ..Default::default() },
            |ui| { saver.tick(ui.ctx()); }
          );
        }"""
        found = findings(body)
        self.assertEqual([(f.code, f.line) for f in found], [("explicit-discard", 2)])

    def test_m28lh_wishlist_platform_output_is_not_a_consumer(self):
        self.assertEqual(codes("""fn test() {
          let mut pass = || {
              let out=ctx.run_ui(RawInput { ..Default::default() }, |ui| {
                  draw(ui);
              });
              assert!(!format!("{:?}",out.platform_output.events).is_empty());
              (edit, focus)
          };
        }"""), ["unconsumed-output"])

    def test_m28lh_game_menus_shapes_and_midframe(self):
        self.assertEqual(codes("""fn fixture() {
          let out = ctx.run_ui(Default::default(), |ui| draw(ui));
          assert!(out.shapes.iter().any(|s| matches!(s, Shape::Rect(_))));
          let mut good = ctx.run_ui(Default::default(), |_| {});
          textures.finish(&mut good);
          ctx.run_ui(Default::default(), |_| {});
          let mut last = ctx.run_ui(Default::default(), |_| {});
          textures.finish(&mut last);
        }"""), ["shapes-only", "discarded-call"])

    def test_m28lh_material_eviction_warmup_and_bare_clear(self):
        found = findings("""fn material() {
          let _ = ctx.run_ui(Default::default(), |_| {});
          let mut out = ctx.run_ui(Default::default(), |ui| paint(ui));
          out.textures_delta.clear();
          assert!(out.shapes.is_empty());
        }""")
        self.assertEqual([(f.code, f.line) for f in found], [("explicit-discard", 2), ("bare-clear", 4)])

    def test_nested_multiline_and_end_pass(self):
        self.assertEqual(codes("""fn fixture() {
          ctx.run_ui(
            RawInput { events: vec![Event::Key { pressed: true }], ..Default::default() },
            |ui| { draw(ui, || { another([1, 2]); }); }
          )
          .textures_delta
          .clear();
          ctx.end_pass();
          let _ = ctx.end_pass();
          let mut ok = ctx.end_pass();
          textures.finish(&mut ok);
        }"""), ["bare-clear", "discarded-call", "explicit-discard"])

    def test_lex_comments_raw_literals_lifetimes(self):
        body = r'''fn demo<'a>(value: &'a str) {
          // ctx.run_ui(...); out.textures_delta.clear();
          /* nested /* .end_pass(); */ comment */
          let sample = r###" quote "## .run_ui(...); { [ "###;
          let bytes = br#" .textures_delta.clear(); "#;
          let normal = "escaped \" and ctx.end_pass();";
          let ch = '}'; let byte = b'('; let esc = '\u{7d}';
          let mut out = ctx.run_ui(Default::default(), |_| {});
          textures.finish(&mut out);
        }'''
        found, frames = lint.scan_text(FILE, body)
        self.assertEqual((found, frames), ([], 1))

    def test_direct_shapes_and_other_output_field(self):
        self.assertEqual(codes("""fn draw() {
          let shapes = ctx.run_ui(Default::default(), |_| {}).shapes;
          let events = ctx.end_pass().platform_output.events;
          render(ctx.run_ui(Default::default(), |_| {}));
        }"""), ["direct-field", "direct-field"])

    def test_explicit_drop_and_unused_dummy(self):
        self.assertEqual(codes("""fn test() {
          drop(ctx.run_ui(Default::default(), |_| {}));
          let dummy = ctx.end_pass();
          let out = ctx.run_ui(Default::default(), |_| {});
          drop(out);
          let out2 = ctx.run_ui(Default::default(), |_| {});
          let _ = out2.textures_delta;
        }"""), ["explicit-discard", "unconsumed-output", "explicit-discard", "explicit-discard"])

    def test_direct_drop_method_and_set_clear_and_non_egui_end_pass(self):
        self.assertEqual(codes("""fn fixture() {
          self.inner.end_pass(pass_index);
          ctx.run_ui(Default::default(), |_| {}).drop_without_applying_deltas();
          let out = ctx.end_pass();
          out.drop_without_applying_deltas();
          let _ = ctx.end_pass().textures_delta;
          let mut next = ctx.end_pass();
          next.textures_delta.set.clear();
        }"""), ["explicit-discard", "explicit-discard", "explicit-discard", "bare-clear"])

    def test_alias_dummy_not_consumption(self):
        self.assertEqual(codes("""fn fixture() {
          let out = ctx.end_pass();
          let dummy = out;
          let good = ctx.end_pass();
          let mut alias = good;
          textures.finish(&mut alias);
        }"""), ["unconsumed-output"])

    def test_all_frames_finish_shared_context_and_real_sampler(self):
        self.assertEqual(codes("""fn test() {
          let mut textures = FrameTextures::default();
          let mut warm = ctx.run_ui(Default::default(), |_| {});
          textures.finish(&mut warm);
          for _ in 0..3 {
              let mut out = ctx.run_ui(Default::default(), |ui| paint(ui));
              textures.with_frame(&mut out, |frame, output| {
                  assert!(frame.image(id).is_some());
                  assert!(!output.shapes.is_empty());
              });
          }
          let mut tail = ctx.end_pass();
          textures.finish(&mut tail);
          drop(tail);
        }"""), [])

    def test_actual_legacy_downloads_and_cover_sampler(self):
        self.assertEqual(codes("""fn fixtures() {
          let mut output = ctx.run_ui(Default::default(), |_| {});
          let sets = std::mem::take(&mut output.textures_delta.set);
          let frees = std::mem::take(&mut output.textures_delta.free);
          for (id, patches) in sets { upload(id, patches); }
          for primitive in ctx.tessellate(output.shapes, output.pixels_per_point) { raster(primitive); }
          for id in frees { resident.remove(&id); }
          let mut out = ctx.run_ui(Default::default(), |_| {});
          upload(&mut out.textures_delta, &mut resident);
          let frees = std::mem::take(&mut out.textures_delta.free);
          assert!(!out.shapes.is_empty());
          for id in frees { resident.remove(&id); }
          let mut atlas_out = ctx.end_pass();
          let atlas = Atlas::from_delta(&mut atlas_out.textures_delta);
          assert!(atlas.pixel(1,2).is_some());
        }"""), [])

    def test_actual_renderer_return_and_transfer(self):
        self.assertEqual(codes("""fn helper() -> egui::FullOutput {
          let out = ctx.run_ui(Default::default(), |_| {});
          out
        }
        fn helper2() -> egui::FullOutput { return ctx.end_pass(); }
        fn helper3() -> egui::FullOutput { ctx.end_pass() }
        fn caller() {
          renderer.submit(ctx.run_ui(Default::default(), |_| {}));
          let out = ctx.end_pass();
          let packet = Frame { textures: out.textures_delta, shapes: out.shapes };
          renderer.submit(packet);
          let mut new = ctx.end_pass();
          let delta = std::mem::take(&mut new.textures_delta);
          renderer.upload(delta);
        }"""), [])

    def test_shadow_overwrite_and_field_only_delta_check(self):
        self.assertEqual(codes("""fn test() {
          let mut out = ctx.run_ui(Default::default(), |_| {});
          assert!(out.textures_delta.set.is_empty());
          let mut out = ctx.run_ui(Default::default(), |_| {});
          tex.finish(&mut out);
          let mut other = ctx.end_pass();
          { let mut other = ctx.end_pass(); tex.finish(&mut other); }
          // Outer remains unconsumed
          assert!(other.shapes.is_empty());
        }"""), ["unconsumed-output", "shapes-only"])

    def test_partial_set_drain_is_not_full_consumer(self):
        self.assertEqual(codes("""fn test() {
          let mut out = ctx.end_pass();
          let set = std::mem::take(&mut out.textures_delta.set);
          for entry in set { upload(entry); }
          let mut next = ctx.end_pass();
          assert!(next.textures_delta.is_empty());
          tex.finish(&mut next);
        }"""), ["unconsumed-output"])

    def test_comments_line_shift_preserves_fingerprint_and_duplicate_count(self):
        base = findings('fn a() { ctx.run_ui(Default::default(), |_| {}); }')
        current = findings('fn a() {\\n // shifted\\n ctx.run_ui(Default::default(), |_| {});\\n ctx.run_ui(Default::default(), |_| {}); }'.replace("\\n", "\n"))
        self.assertEqual(base[0].key(), current[0].key())
        self.assertEqual(current[0].key(), current[1].key())

    def test_empty_scan_and_absolute_root_fail(self):
        with tempfile.TemporaryDirectory(prefix="lint-empty-") as tmp:
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", tmp]), 2)
                self.assertEqual(lint.main(["--root", "."]), 2)

    def test_cli_base_commit_only_new_violations_and_untracked(self):
        with tempfile.TemporaryDirectory(prefix="lint-git-") as tmp:
            root = Path(tmp)
            f = root / FILE
            f.parent.mkdir(parents=True)
            old = "fn a() { ctx.run_ui(Default::default(), |_| {}); }\n"
            f.write_text(old, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env, stderr=subprocess.STDOUT).decode().strip()
            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture")
            base = git("rev-parse", "HEAD")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
                self.assertEqual(lint.main(["--root", str(root), "--base", base]), 0)
            self.assertIn("0 new since", out.getvalue())
            f.write_text("// line shift\n" + old, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(root), "--base", base]), 0)
            f.write_text(old.replace("; }", "; ctx.run_ui(Default::default(), |_| {}); }"), encoding="utf-8")
            git("update-index", "--assume-unchanged", FILE)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base]), 1)
            self.assertIn("1 new since", out.getvalue())
            git("update-index", "--no-assume-unchanged", FILE)
            (f.parent / "new.rs").write_text("fn b(){ ctx.end_pass(); }", encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base]), 1)
            self.assertIn("2 new since", out.getvalue())
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(root), "--base", base[:8]]), 2)
                self.assertEqual(lint.main(["--root", str(root), "--base", "f"*40]), 2)

    def test_actual_scope_paths_and_vendor_exclusion(self):
        with tempfile.TemporaryDirectory(prefix="lint-scope-") as tmp:
            root = Path(tmp)
            paths = [
                "apps/desktop/src/a.rs", "tools/steam-ui-headless/src/b.rs",
                "crates/ui/tests/c.rs", "tools/odin3-decky-host-check/src/d.rs",
                "vendor/egui/src/e.rs", "apps/desktop/target/generated/src/f.rs",
            ]
            for path in paths:
                p = root / path
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("fn a(){ ctx.end_pass(); }", encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
            self.assertIn("4 Rust files; 4 frame calls; 4 total violations", out.getvalue())
            self.assertNotIn("vendor/egui", out.getvalue())


if __name__ == "__main__":
    unittest.main(verbosity=2)
