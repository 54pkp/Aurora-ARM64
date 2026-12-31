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
    def test_context_writers_frozen_receipts_and_source_lines(self):
        # Frozen framegen_status, chat_render and Odin gates. Do not confuse
        # the nested eager Option filter with a deferred Iterator/closure.
        source = """use egui::{Context, Pos2, Rect};
fn publish_pipeline_preference(ctx: &egui::Context, scope: Option<PipelinePreferenceScope>) {
    let key = egui::Id::unique(PIPELINE_PREFERENCE_KEY);
    ctx.data_mut(|d| {
        if let Some(scope) = scope.filter(|s| s.viewport == ctx.viewport_id()) {
            d.insert_temp(key, scope);
        }
    });
}
fn remove(ctx: &egui::Context) { egui::Popup::close_all(ctx);
    ctx.data_mut(|data| { for viewport in [ctx.viewport_id(), egui::ViewportId::ROOT] {
        data.remove::<egui::Id>(image_review_error_id(viewport));
    }});
}
fn publish_native_replay_gate(ctx: &Context) {
    if ctx.will_discard() { return; }
    ctx.data_mut(|data| data.insert_temp(native_replay_gate_id(), NativeReplayGate {
        frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
        viewport: ctx.viewport_id(),
    }));
}"""
        fs = findings(source)
        self.assertEqual([f.line for f in fs], [5, 11, 18, 18, 19])
        self.assertEqual({f.code for f in fs}, {"context-write-reentry"})
        self.assertIn("before entering", lint.REASONS[fs[0].code])

    def test_context_write_scope_and_non_context_controls(self):
        # Independent functions: a conservative shadow rejection in one must
        # not accidentally make all subsequent negative controls pass.
        for body in (
            "let id = ctx.viewport_id(); ctx.data_mut(|d| d.insert_temp(id, 1));",
            "ctx.data_mut(|d| d.insert_temp(other.viewport_id(), 1));",
            "ctx.data_mut(|d| ctx.clone().viewport_id());",
            "let copied = ctx.clone(); ctx.data_mut(|d| copied.viewport_id());",
            "ctx.data_mut(|ctx| ctx.viewport_id());",
            "ctx.data_mut(|d| { let ctx = other; ctx.viewport_id() });",
            "ctx.data_mut(|d| { let Some(ctx) = other() else { return }; ctx.viewport_id() });",
            "ctx.data_mut(|d| { match other { Some(ctx) => ctx.viewport_id(), None => 0 } });",
            "ctx.data_mut(|d| later(|| ctx.viewport_id()));",
            "ctx.data_mut(|d| values.iter().filter(|item| item.viewport == ctx.viewport_id()));",
            "ctx.data_mut(|d| other.ctx.viewport_id());",
            "other.ctx.data_mut(|d| ctx.viewport_id());",
            "ctx.data_mut(|d| quote!(ctx.viewport_id()));",
            "quote! { ctx.data_mut(|d| ctx.viewport_id()); }",
            'ctx.data_mut(|d| r#"ctx.viewport_id()"#);  /* ctx.data_mut(|d| ctx.viewport_id()); */',
            # The frozen detail.rs getter is under data()/self.read, not a writer.
            "ctx.data(|d| d.get_temp::<T>(id).is_some_and(|receipt| receipt.frame == ctx.cumulative_frame_nr()));",
        ):
            with self.subTest(body=body):
                self.assertEqual(codes("fn f(ctx: &egui::Context, other: &egui::Context) {" + body + "}"), [])
        for prefix, ty in (("", "foreign::Context"), ("", "Context"),
                           ("use foreign::Context;", "Context"),
                           ("use foreign as egui;", "egui::Context"),
                           ("mod egui { pub struct Context; }", "egui::Context")):
            with self.subTest(prefix=prefix, ty=ty):
                self.assertEqual(codes(prefix + "fn f(ctx: &" + ty
                                       + ") { ctx.data_mut(|d| ctx.viewport_id()); }"), [])

    def test_context_cli_counts_extra_lock_and_keeps_original_texture_debt(self):
        old = ("fn test(ctx: &egui::Context) {\n"
               "    ctx.end_pass();\n"
               "    ctx.data_mut(|d| ctx.viewport_id());\n}\n")
        with tempfile.TemporaryDirectory(prefix="lock-delta-") as tmp:
            root = Path(tmp)
            f = root / FILE
            f.parent.mkdir(parents=True)
            f.write_text(old, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env).decode().strip()
            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "base")
            args = ["--root", str(root), "--base", git("rev-parse", "HEAD"), "--changed-only"]
            line = "ctx.data_mut(|d| ctx.viewport_id());"
            for body, added in (("// shifted\n" + old, 0),
                                (old.replace(line, line + "\n" + line), 1),
                                (old.replace(line, "let id = ctx.viewport_id(); ctx.data_mut(|d| d.put(id));"), 0)):
                f.write_text(body, encoding="utf-8")
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    self.assertEqual(lint.main(args), int(bool(added)))
                self.assertIn(f"{added} new violations", out.getvalue())
                if added:
                    self.assertIn("ctx.data_mut(...) -> ctx.viewport_id()", out.getvalue())
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
            self.assertIn("discarded-call", out.getvalue())

    def test_context_other_writers_default_constructor_and_debt(self):
        source = """fn f() { let local = egui::Context::default();
            local.memory_mut(|m| local.viewport_id());
            local.output_mut(move |o| local.cumulative_pass_nr());
            local.input_mut(|i| local.cumulative_frame_nr());
            local.graphics_mut(|g| local.viewport_id());
            local.input(|i| local.viewport_id());
            local.graphics(|g| local.cumulative_pass_nr());
            local.output(|o| local.cumulative_frame_nr());
            local.data(|d| local.cumulative_pass_nr());
            out.textures_delta.clear();
        }"""
        fs = findings(source)
        self.assertEqual([f.code for f in fs], ["context-write-reentry"]*7 + ["bare-clear"])
        self.assertEqual(fs[0].key(), findings("// line shift\n" + source)[0].key())
        twice = source.replace("local.memory_mut(|m| local.viewport_id());",
                               "local.memory_mut(|m| local.viewport_id());"*2)
        self.assertEqual([f.key() for f in findings(twice)].count(fs[0].key()), 2)

    def test_context_indirect_real_deadlocks_controller_and_chat_picker(self):
        # Real deadlock #1: apps/desktop/src/bigpicture/steam_ui/controller.rs
        # offer_overview_toggle passes `ui` into overview_toggle_witness_id inside data_mut.
        controller = """use egui::{Align2, Id, Rect, Ui, pos2, vec2};
fn overview_toggle_witness_id(ui: &Ui, app: AppId) -> Id {
    overview_extended_buttons_id(app).with(("dispatch-witness", ui.ctx().viewport_id()))
}
fn offer_overview_toggle(ui: &Ui, app: AppId, rect: Rect, projection: Id, expected: bool) {
    let receipt = OverviewToggleWitness { frame: ui.ctx().cumulative_frame_nr(), rect, projection, expected };
    ui.ctx().data_mut(|d| d.insert_temp(overview_toggle_witness_id(ui, app), receipt));
}
fn take_overview_toggle_witness(ui: &Ui, app: AppId) -> bool {
    let key = overview_toggle_witness_id(ui, app);
    let seen = ui.ctx().data_mut(|d| d.get_temp::<OverviewToggleWitness>(key));
    seen.is_some()
}
fn offer_overview_paddle(ui: &Ui, app: AppId, receipt: OverviewPaddleWitness) {
    let key = overview_toggle_witness_id(ui, app);
    ui.ctx().data_mut(|d| d.insert_temp(key, receipt));
}"""
        fs = findings(controller)
        self.assertEqual([(f.line, f.code) for f in fs], [(7, "context-write-reentry")])
        self.assertEqual(fs[0].detail, "ui.ctx().data_mut(...) -> overview_toggle_witness_id(...) -> ui.ctx().viewport_id()")

        # Real deadlock #2: apps/desktop/src/builtin/chat_image_picker.rs
        # mod tests inherits review_error_id via `use super::*;` and passes `&ctx` inside data_mut.
        chat_picker = """use egui::{Align, Id, Key, Layout, Ui, vec2};
pub(super) fn review_error_id(ctx: &egui::Context) -> Id {
    Id::unique(("chat-image-review-error", ctx.viewport_id()))
}
pub(super) fn clear_review_error(ctx: &egui::Context) {
    let error_id = review_error_id(ctx);
    ctx.data_mut(|data| data.remove::<Id>(error_id));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_pass_group_visit_retires_direct_review_but_keeps_local_draft() {
        let ctx = egui::Context::default();
        let id = Id::unique("synthetic-direct-attachment");
        assert!(!observe_attachment_surface(&ctx, AttachmentSurface::Direct(id)));
        replace_image_draft(&ctx, 1, 4, recipient, Some(p.clone()));
        ctx.data_mut(|data| {
            data.insert_temp(id, client::ChatAttachment::Image(p.clone()));
            data.insert_temp(review_error_id(&ctx), id);
        });
        assert!(ctx.data(|data| data.get_temp::<Id>(review_error_id(&ctx))).is_none());
    }
}"""
        fs2 = findings(chat_picker)
        self.assertEqual([(f.line, f.code) for f in fs2], [(20, "context-write-reentry")])
        self.assertEqual(fs2[0].detail, "ctx.data_mut(...) -> review_error_id(...) -> ctx.viewport_id()")

    def test_context_indirect_ui_wrappers_same_origin_and_multihop(self):
        # Covers ui.data_mut, non-0th param index, helper defined after caller,
        # same-origin local borrow `let c = ui.ctx()` / `let b = &ctx`, multi-hop
        # helpers, super:: / self:: paths, direct ui.ctx() reentry, and logical OR.
        source = """use egui::{Id, Ui};
fn open_detail_downloads(bp: &mut BigPicture, ui: &Ui, entry: Entry) {
    ui.data_mut(|d| d.insert_temp(detail_download_entry_key(bp, ui), entry));
}
fn detail_download_entry_key(bp: &BigPicture, ui: &Ui) -> Id {
    Id::new(("bp-detail-download-entry", ui.ctx().viewport_id(), bp.in_game()))
}
fn confirm_stop_frame(ctx: &egui::Context, frame: u64, a: bool, b: bool) {
    let first = confirm_stop_dismiss_id(ctx);
    ctx.data_mut(|d| d.insert_temp(first, frame));
    egui::Modal::new(first).show(ctx, |ui| { let _ = ctx.content_rect(); });
    ctx.data_mut(|d| {
        if a || b {
            d.insert_temp(confirm_stop_dismiss_id(ctx), frame);
        }
    });
}
fn confirm_stop_dismiss_id(ctx: &egui::Context) -> Id {
    Id::unique(("overlay-confirm-stop-dismiss", ctx.viewport_id()))
}
fn outer_key(ctx: &egui::Context) -> Id {
    inner_pass_key(ctx)
}
fn inner_pass_key(ctx: &egui::Context) -> Id {
    Id::new(ctx.cumulative_pass_nr())
}
fn same_origin_and_multihop(ui: &Ui, ctx: &egui::Context) {
    let c = ui.ctx();
    c.data_mut(|d| d.insert_temp(detail_download_entry_key(&bp, ui), 1));
    ui.ctx().data_mut(|d| d.insert_temp(confirm_stop_dismiss_id(c), 1));
    let borrowed = &ctx;
    ctx.memory_mut(|m| m.data.insert_temp(self::outer_key(borrowed), 1));
    ui.ctx().data_mut(|d| d.insert_temp(Id::new(ui.ctx().viewport_id()), 1));
    ui.data_mut(|d| d.insert_temp(Id::new(ui.ctx().cumulative_frame_nr()), 1));
}
mod sub {
    fn via_super(ctx: &egui::Context) {
        ctx.input_mut(|_| { let _ = super::confirm_stop_dismiss_id(ctx); });
    }
}"""
        fs = findings(source)
        self.assertEqual([(f.line, f.code) for f in fs], [
            (3, "context-write-reentry"),
            (14, "context-write-reentry"),
            (29, "context-write-reentry"),
            (30, "context-write-reentry"),
            (32, "context-write-reentry"),
            (33, "context-write-reentry"),
            (34, "context-write-reentry"),
            (38, "context-write-reentry"),
        ])
        self.assertIn("outer_key(...) -> inner_pass_key(...) -> ctx.cumulative_pass_nr()", fs[4].detail)

        # Submodule file with `use super::*;` passing `ui.ctx()` to `&egui::Context` helper
        # (store_shelf.rs pattern).
        shelf = """use super::*;
fn return_key(ctx: &egui::Context) -> Id {
    Id::unique(("native-shelf-logical-return", ctx.viewport_id()))
}
pub(super) fn page(ui: &mut Ui) {
    ui.ctx().data_mut(|d| d.remove::<ShelfReturn>(return_key(ui.ctx())));
}"""
        sfs = findings(shelf)
        self.assertEqual([(f.line, f.code) for f in sfs], [(6, "context-write-reentry")])
        self.assertEqual(sfs[0].detail, "ui.ctx().data_mut(...) -> return_key(...) -> ctx.viewport_id()")

    def test_context_indirect_valid_controls_and_non_reentry(self):
        helpers = """use egui::{Id, Ui};
fn ctx_key(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) }
fn ui_key(ui: &Ui) -> Id { Id::new(ui.ctx().viewport_id()) }
fn pick_second(first: &egui::Context, second: &egui::Context) -> Id { Id::new(second.viewport_id()) }
fn deferred_key(ctx: &egui::Context) -> impl FnOnce() -> egui::ViewportId + '_ { move || ctx.viewport_id() }
async fn async_key(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) }
fn async_block_key(ctx: &egui::Context) { let _ = async { ctx.viewport_id() }; }
fn string_only_key(ctx: &egui::Context) -> Id {
    // ctx.viewport_id()
    let _ = "ctx.viewport_id()";
    let _ = r#"ctx.cumulative_frame_nr()"#;
    Id::new("static")
}
fn macro_only_key(ctx: &egui::Context) { quote!(ctx.viewport_id()); }
fn safe_ui_key(ui: &Ui) -> Id { Id::new((ui.clip_rect(), ui.layer_id())) }
"""
        for body in (
            # Snapshot outside lock
            "let k = ctx_key(ctx); ctx.data_mut(|d| d.insert_temp(k, 1));",
            "let k = ui_key(ui); ui.ctx().data_mut(|d| d.insert_temp(k, 1));",
            # Different Context / Ui or non-reading parameter position
            "ctx.data_mut(|d| d.insert_temp(ctx_key(other), 1));",
            "ui.ctx().data_mut(|d| d.insert_temp(ui_key(other_ui), 1));",
            "ctx.data_mut(|d| d.insert_temp(pick_second(ctx, other), 1));",
            "let c = ui.ctx(); c.data_mut(|d| d.insert_temp(ui_key(other_ui), 1));",
            "let c = ui.ctx(); let ui = other_ui; c.data_mut(|d| d.insert_temp(ui_key(ui), 1));",
            # Shadowing, reassignment, mutable borrow, and clone
            "ctx.data_mut(|ctx| ctx_key(ctx));",
            "ctx.data_mut(|d| { let ctx = other; ctx_key(ctx) });",
            "ctx.data_mut(|d| { let Some(ctx) = maybe() else { return }; ctx_key(ctx); });",
            "ctx.data_mut(|d| { match maybe() { Some(ctx) => ctx_key(ctx), None => Id::NULL } });",
            "ctx.data_mut(|ctx_key| ctx_key(ctx));",
            "let mut ctx = egui::Context::default(); ctx = other.clone(); ctx.data_mut(|d| ctx_key(&ctx));",
            "let mut ctx = egui::Context::default(); swap(&mut ctx, &mut other_mut); ctx.data_mut(|d| ctx_key(&ctx));",
            "ctx.data_mut(|d| ctx_key(&ctx.clone()));",
            "let copied = ctx.clone(); ctx.data_mut(|d| ctx_key(&copied));",
            # Deferred closures / lazy iterator / async helpers
            "ctx.data_mut(|d| later(|| ctx_key(ctx)));",
            "ctx.data_mut(|d| values.iter().filter(|item| item.id == ctx_key(ctx)));",
            "ctx.data_mut(|d| { let _f = deferred_key(ctx); });",
            "ctx.data_mut(|d| { let _f = async_key(ctx); });",
            "ctx.data_mut(|d| async_block_key(ctx));",
            # Strings, comments, macros, and non-getter helpers
            'ctx.data_mut(|d| { /* ctx_key(ctx) */ let _ = "ctx_key(ctx)"; let _ = r#"ui_key(ui)"#; });',
            "ctx.data_mut(|d| quote!(ctx_key(ctx)));",
            "ctx.data_mut(|d| string_only_key(ctx));",
            "ctx.data_mut(|d| macro_only_key(ctx));",
            "ui.ctx().data_mut(|d| safe_ui_key(ui));",
            # Read-only data() lock
            "ctx.data(|d| d.get_temp::<Id>(ctx_key(ctx)));",
            "ui.ctx().data(|d| d.get_temp::<Id>(ui_key(ui)));",
            # Shadowed helper name
            "let ctx_key = |_| Id::NULL; ctx.data_mut(|d| d.insert_temp(ctx_key(ctx), 1));",
        ):
            with self.subTest(body=body):
                src = (helpers
                       + "fn caller(ctx: &egui::Context, other: &egui::Context, ui: &Ui, other_ui: &Ui) {"
                       + body + "}")
                self.assertEqual(codes(src), [])

        # Non-egui types, sibling modules, and shadowed/imported helper names.
        for src in (
            "fn k(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) } "
            "fn f(ui: &Ui) { ui.ctx().data_mut(|d| k(ui.ctx())); }",
            "use super::*; struct Ui; fn k(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) } "
            "fn f(ui: &Ui) { ui.ctx().data_mut(|d| k(ui.ctx())); }",
            "fn k(ui: &foreign::Ui) -> Id { Id::new(ui.ctx().viewport_id()) } "
            "fn f(ui: &foreign::Ui) { ui.ctx().data_mut(|d| k(ui)); }",
            "mod egui { pub struct Ui; } use egui::Ui; "
            "fn k(ui: &Ui) -> Id { Id::new(ui.ctx().viewport_id()) } "
            "fn f(ui: &Ui) { ui.ctx().data_mut(|d| k(ui)); }",
            "mod a { fn k(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) } } "
            "mod b { fn f(ctx: &egui::Context) { ctx.data_mut(|d| k(ctx)); } }",
            "fn k(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) } "
            "fn f(ctx: &egui::Context, k: impl Fn(&egui::Context)) { ctx.data_mut(|d| k(ctx)); }",
            "mod m { use other::k; fn f(ctx: &egui::Context) { ctx.data_mut(|d| k(ctx)); } } "
            "fn k(ctx: &egui::Context) -> Id { Id::new(ctx.viewport_id()) }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), [])

    def test_context_indirect_cli_delta_and_fingerprint_stability(self):
        old = (
            "use egui::{Id, Ui};\n"
            "fn witness_id(ui: &Ui) -> Id { Id::new(ui.ctx().viewport_id()) }\n"
            "fn offer(ui: &Ui) {\n"
            "    ui.ctx().end_pass();\n"
            "    ui.ctx().data_mut(|d| d.insert_temp(witness_id(ui), 1));\n"
            "}\n"
        )
        with tempfile.TemporaryDirectory(prefix="indirect-lock-delta-") as tmp:
            root = Path(tmp)
            f = root / FILE
            f.parent.mkdir(parents=True)
            f.write_text(old, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env).decode().strip()
            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "base")
            args = ["--root", str(root), "--base", git("rev-parse", "HEAD"), "--changed-only"]
            line = "    ui.ctx().data_mut(|d| d.insert_temp(witness_id(ui), 1));"
            fixed = "    let key = witness_id(ui);\n    ui.ctx().data_mut(|d| d.insert_temp(key, 1));"
            for body, added in (("// shifted\n" + old, 0),
                                (old.replace(line, line + "\n" + line), 1),
                                (old.replace(line, fixed), 0)):
                f.write_text(body, encoding="utf-8")
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    self.assertEqual(lint.main(args), int(bool(added)))
                self.assertIn(f"{added} new violations", out.getvalue())
                if added:
                    self.assertIn("ui.ctx().data_mut(...) -> witness_id(...) -> ui.ctx().viewport_id()", out.getvalue())
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
            self.assertIn("discarded-call", out.getvalue())

    def test_extracted_helper_uses_caller_cache(self):
        # Frozen library_search_entry regression: refactoring the frame loop
        # into a sibling fn left the cache declaration in its original caller.
        body = """mod tests {
            fn long_header() {
                let ctx = search_paint_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let title = localized_title();
                exercise(&ctx, &title);
            }
            fn exercise(ctx: &egui::Context, title: &str) {
                for s in scales() {
                    let mut out = ctx.run_ui(input(s), |ui| paint(ui, title));
                    textures.with_frame(&mut out, |frame, output| inspect(frame, output));
                }
            }
        }"""
        self.assertEqual([(f.code, f.line) for f in findings(body)], [("misplaced-frame-cache", 11)])
        simpler = body.replace("ctx.run_ui(input(s), |ui| paint(ui, title))", "ctx.end_pass()")
        self.assertEqual(codes(simpler.replace("with_frame(&mut out, |frame, output| inspect(frame, output))",
                                               "finish(&mut out)")), ["misplaced-frame-cache"])
        # Two unused callers do not multiply one unbound use; old diagnostics
        # on a separate frame remain observable.
        self.assertEqual(codes(body.replace("fn exercise(", "fn second() { let textures = "
                              "FrameTextures::default(); exercise(&ctx, &title); } fn exercise(")
                              .replace("for s in scales()", "ctx.end_pass(); for s in scales()")),
                         ["discarded-call", "misplaced-frame-cache"])

    def test_extracted_helper_legitimate_bindings(self):
        decl = "let mut atlas = FrameTextures::default(); "
        call = "draw(&ctx);"
        caller = "fn test() { " + decl + call + " } "
        frame = "let mut out = ctx.end_pass(); "
        finish = "atlas.finish(&mut out);"
        helper = "fn draw(ctx: &Context) { " + frame + finish + " }"
        for src in [
            "fn test() { " + decl + frame + finish + " }",                        # same fn
            "fn test() { " + decl + "let mut draw = || { " + frame + finish + " }; draw(); }",
            caller.replace(call, "draw(&ctx, &mut atlas);")
            + helper.replace("ctx: &Context", "ctx: &Context, atlas: &mut FrameTextures"),
            caller + helper.replace(frame, decl + frame),                         # retained local
            caller + helper.replace(frame, "let atlas = &mut owner.cache; " + frame),
            caller + helper.replace(frame, "let (atlas, _) = current_pair(); " + frame),
            caller + helper.replace(frame + finish, "each(|atlas| { " + frame + finish + " });"),
            caller + helper.replace("atlas.finish", "harness.atlas.finish"),
            caller + helper.replace("atlas.finish", "current::atlas.finish"),
            caller.replace(decl, "use other_helpers::*; " + decl) + helper,
            caller + helper.replace(frame, "use resources::*; " + frame),
            "use resources::{current as atlas}; " + caller + helper,
            caller.replace(call, "other(&ctx);") + helper,                        # not its helper
            caller.replace("fn test()", "fn test(draw: impl Fn(&Context))") + helper,
            "mod a { " + caller + " } mod b { " + helper + " }",                  # sibling modules
            caller + helper.replace("atlas.finish", "paint_cache.finish"),
            caller + helper.replace("ctx.end_pass()", "next_packet()"),           # not a frame
        ]:
            with self.subTest(src=src):
                self.assertNotIn("misplaced-frame-cache", codes(src))

    def test_loop_local_cache_consumes_outer_context(self):
        alloc = "let mut tex = crate::test_textures::FrameTextures::default();"
        frame = "let mut img = surface.run_ui(input, |_| {});"
        for head in ["for item in cases", "while again()", "loop"]:
            for statements in [alloc + frame, frame + alloc]:
                with self.subTest(head=head, statements=statements):
                    body = ("fn draw() { let surface = egui::Context::default(); "
                            + head + " {" + statements + "tex.with_frame(&mut img, |_| {}); } }")
                    self.assertEqual(codes(body), ["loop-cache-reset"])

    def test_loop_context_cache_scope_and_consumer_controls(self):
        alloc = "let mut tex = FrameTextures::default();"
        ctx = "let surface = egui::Context::default();"
        frame = "let mut img = surface.end_pass();"
        finish = "tex.finish(&mut img);"
        cases = [
            "for x in xs {" + ctx + alloc + frame + finish + "}",
            ctx + alloc + "for x in xs {" + frame + finish + "}",
            ctx + "for x in xs {" + alloc + frame + "finish_frame(&surface, &mut img);}",
            ctx + "for x in xs {" + alloc + frame +
            "sampler.apply(img.textures_delta); tex.finish(&mut unrelated);}",
            ctx + "for surface in other_contexts {" + alloc + frame + finish + "}",
            "{" + ctx + "} for x in xs {" + alloc + frame + finish + "}",
            ctx + "for x in xs { let surface = next_context(); " + alloc + frame + finish + "}",
            ctx + "for x in xs {" + alloc + " let mut tex = persistent(); " + frame + finish + "}",
            ctx + "for x in xs {" + alloc + frame + "let mut img = next_frame(); " + finish + "}",
            ctx + "for x in xs {" + alloc + frame + "{ let mut tex = persistent();" + finish + "}}",
            ctx.replace("let surface", "let mut surface") + "for x in xs {" + alloc + frame + finish
            + "surface = egui::Context::default();}",
            ctx + "for x in xs {" + alloc + "std::mem::swap(&mut tex, &mut resident);" + frame + finish + "}",
            ctx + "for x in xs {let (surface, _) = another_pair(); " + alloc + frame + finish + "}",
            ctx + "for x in xs {contexts.iter().for_each(|surface| {" + alloc + frame + finish + "});}",
            ctx.replace("egui::Context", "unrelated::Context") + "for x in xs {" + alloc + frame + finish + "}",
        ]
        for body in cases:
            with self.subTest(body=body):
                self.assertNotIn("loop-cache-reset", codes("fn draw() {" + body + "}"))

    def test_loop_helper_resets_only_its_own_consumed_frame_cache(self):
        body = """struct Harness<'a> { source: &'a egui::Context, cache: FrameTextures }
        impl Harness<'_> {
            fn step(&mut self) {
                let mut paint = self.source.run_ui(input, |ui| render(ui));
                self.cache.finish(&mut paint);
            }
        }
        fn render_cases() {
            let native = egui::Context::default();
            for row in inputs {
                let mut harness = Harness {
                    source: &native,
                    cache: crate::test_textures::FrameTextures::default(),
                };
                harness.step();
            }
        }"""
        self.assertEqual([(f.code, f.line) for f in findings(body)], [("loop-cache-reset", 13)])
        for modified in [
            body.replace("let mut harness", "let native = egui::Context::default(); let mut harness"),
            body.replace("self.cache.finish(&mut paint)", "finish_frame(self.source, &mut paint)"),
            body.replace("self.cache.finish(&mut paint)", "actual_sampler.apply(paint.textures_delta)"),
            body.replace("Harness {\n", "Unrelated {\n"),
            body.replace("self.cache.finish", "self.other.finish"),
            body.replace("self.source.run_ui", "self.other.run_ui"),
            body.replace("let mut paint = self.source", "let mut paint = other.source"),
            body.replace("for row in inputs", "for (native, row) in inputs"),
            body.replace("harness.step();", "drop(harness);"),
            body.replace("harness.step();", "harness.cache = retain(&mut saved); harness.step();"),
            body.replace("let native = egui::Context::default();",
                         "struct Harness<'a> { source: &'a egui::Context, cache: FrameTextures } "
                         "impl Harness<'_> { fn step(&mut self) {} } let native = egui::Context::default();"),
        ]:
            with self.subTest(body=modified):
                self.assertNotIn("loop-cache-reset", codes(modified))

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
        }"""), ["unconsumed-output", "panic-before-finish"])
        self.assertEqual(codes("""fn test() {
          let mut out = ctx.end_pass();
          let set = std::mem::take(&mut out.textures_delta.set);
          for entry in set { upload(entry); }
          let mut next = ctx.end_pass();
          tex.with_frame(&mut next, |_, output| {
            assert!(output.textures_delta.is_empty());
          });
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

    def test_finish_frame_with_ctx_and_mut_output_compatible(self):
        self.assertEqual(codes("""fn test() {
          let mut textures = FrameTextures::default();
          let mut warm = ctx.run_ui(Default::default(), |_| {});
          textures.finish_frame(&ctx, &mut warm);
          let mut second = ctx.end_pass();
          finish_frame(&ctx, &mut second);
          let mut third = ctx.run_ui(Default::default(), |ui| paint(ui));
          textures.with_frame(&mut third, |frame, output| {
              assert!(frame.image(id).is_some());
              assert!(!output.shapes.is_empty());
          });
          let mut fourth = ctx.end_pass();
          textures.finish(&mut fourth);
        }"""), [])

    def test_free_clear_and_mem_take_direct_discard_variants(self):
        self.assertEqual(codes("""fn fixture() {
          let mut a = ctx.end_pass();
          a.textures_delta.free.clear();
          let mut b = ctx.end_pass();
          b.textures_delta.set.clear();
          ctx.run_ui(Default::default(), |_| {}).textures_delta.free.clear();
          let mut c = ctx.end_pass();
          let _ = std::mem::take(&mut c.textures_delta);
          let mut d = ctx.end_pass();
          std::mem::take(&mut d.textures_delta);
          let mut e = ctx.end_pass();
          drop(std::mem::take(&mut e.textures_delta));
          let mut f = ctx.end_pass();
          let delta = std::mem::take(&mut f.textures_delta);
          drop(delta);
          let mut g = ctx.end_pass();
          let unused_delta = std::mem::take(&mut g.textures_delta);
          let mut h = ctx.end_pass();
          let _ = std::mem::take(&mut h.textures_delta.set);
          let _ = std::mem::take(&mut h.textures_delta.free);
          let mut k = ctx.end_pass();
          let sets = std::mem::take(&mut k.textures_delta.set);
          let frees = std::mem::take(&mut k.textures_delta.free);
          drop(sets);
          drop(frees);
          let mut m = ctx.end_pass();
          let unused_sets = std::mem::take(&mut m.textures_delta.set);
          let unused_frees = std::mem::take(&mut m.textures_delta.free);
          let mut n = ctx.end_pass();
          std::mem::take(&mut n.textures_delta).clear();
        }"""), [
            "bare-clear",
            "bare-clear",
            "bare-clear",
            "explicit-discard",
            "explicit-discard",
            "explicit-discard",
            "explicit-discard",
            "unconsumed-output",
            "explicit-discard",
            "explicit-discard",
            "unconsumed-output",
            "explicit-discard",
        ])

    def test_mem_take_legitimate_renderer_consumers_not_flagged(self):
        self.assertEqual(codes("""fn renderer_consumers() {
          let mut a = ctx.run_ui(Default::default(), |_| {});
          renderer.upload(std::mem::take(&mut a.textures_delta));
          let mut b = ctx.end_pass();
          let delta = std::mem::take(&mut b.textures_delta);
          if !delta.is_empty() {
              renderer.upload(delta);
          }
          let mut c = ctx.end_pass();
          let mut delta2 = std::mem::take(&mut c.textures_delta);
          renderer.apply(&mut delta2);
          let mut d = ctx.end_pass();
          self.pending = std::mem::take(&mut d.textures_delta);
          let mut e = ctx.end_pass();
          let sets = std::mem::take(&mut e.textures_delta.set);
          let frees = std::mem::take(&mut e.textures_delta.free);
          renderer.apply_parts(sets, frees);
        }"""), [])

    def test_mem_forget_discards_output_and_delta(self):
        self.assertEqual(codes("""fn fixture() {
          std::mem::forget(ctx.run_ui(Default::default(), |_| {}));
          core::mem::forget(ctx.end_pass().textures_delta);
          let out = ctx.end_pass();
          mem::forget(out);
          let out2 = ctx.end_pass();
          std::mem::forget(out2.textures_delta);
          let out3 = ctx.end_pass();
          let alias = out3;
          ::std::mem::forget::<egui::FullOutput>(alias);
          let mut out4 = ctx.end_pass();
          std::mem::forget(std::mem::take(&mut out4.textures_delta));
          let mut out5 = ctx.end_pass();
          let delta = std::mem::take(&mut out5.textures_delta);
          core::mem::forget(delta);
          let out6 = ctx.end_pass();
          let delta = out6.textures_delta;
          std::mem::forget(delta);
          let mut out7 = ctx.end_pass();
          let sets = std::mem::take(&mut out7.textures_delta.set);
          let frees = std::mem::take(&mut out7.textures_delta.free);
          mem::forget(sets);
          mem::forget(frees);
        }"""), ["explicit-discard"] * 9)

    def test_explicitly_typed_forget_without_local_producer(self):
        body = """fn helper(out: egui::FullOutput, delta: egui::TexturesDelta, shared: Shared) {
          std::mem::forget(out);
          core::mem::forget(delta);
          std::mem::forget(shared);
          mem::forget(other.textures_delta);
          std::mem::forget(egui::TexturesDelta::default());
          mem::forget::<egui::FullOutput>(frame);
          let delta: egui::TexturesDelta = make_delta();
          mem::forget(delta);
          let out = Shared::default(); // shadows typed parameter
          mem::forget(out);
          let delta_ref: &egui::TexturesDelta = &existing;
          mem::forget(delta_ref);
          mem::forget::<Option<egui::TexturesDelta>>(maybe);
        }"""
        found, frames = lint.scan_text(FILE, body)
        self.assertEqual(([f.code for f in found], frames), (["explicit-discard"] * 6, 0))
        self.assertEqual(codes("""fn no_duplicate() {
          let out: egui::FullOutput = ctx.end_pass();
          mem::forget(out);
          let out = ctx.end_pass();
          mem::forget(out.textures_delta);
          mem::forget::<egui::FullOutput>(ctx.end_pass());
          let mut other = ctx.end_pass();
          let delta: egui::TexturesDelta = std::mem::take(&mut other.textures_delta);
          mem::forget(delta);
          let mut tail = ctx.end_pass();
          mem::forget::<egui::TexturesDelta>(std::mem::take(&mut tail.textures_delta));
        }"""), ["explicit-discard"] * 5)

    def test_temporary_frame_cache_finish_with_frame_and_hints(self):
        body = """fn temporary() {
          crate::test_textures::FrameTextures::default().finish(&mut out);
          FrameTextures :: default ( ) . with_frame(&mut output, |frame, output| {
            assert!(frame.image(id).is_some());
            assert!(!output.shapes.is_empty());
          });
          let mut next = ctx.end_pass();
          FrameTextures::default().finish(&mut next);
        }"""
        self.assertEqual(codes(body), ["temporary-frame-cache"] * 3)
        found, frames = lint.scan_text(FILE, "fn alone() { FrameTextures::default().finish(&mut out); }")
        self.assertEqual(([f.code for f in found], frames), (["temporary-frame-cache"], 0))

    def test_real_upload_free_persistent_context_and_unrelated_forget(self):
        self.assertEqual(codes("""fn genuine() {
          let mut textures = FrameTextures::default();
          let mut warm = ctx.run_ui(Default::default(), |_| {});
          textures.finish(&mut warm);
          for n in 0..3 {
            let mut out = ctx.run_ui(Default::default(), |_| {});
            textures.with_frame(&mut out, |frame, output| {
              assert!(frame.image(id).is_some());
              assert!(!output.shapes.is_empty());
            });
          }
          let mut ctx_owned = ctx.end_pass();
          finish_frame(&ctx, &mut ctx_owned);
          let mut real = ctx.end_pass();
          let sets = std::mem::take(&mut real.textures_delta.set);
          let frees = std::mem::take(&mut real.textures_delta.free);
          for (id, image) in sets { sampler.upload(id, image); }
          for id in frees { sampler.remove(&id); }
          let output = ctx.end_pass();
          let delta = output.textures_delta;
          renderer.upload(delta);
          std::mem::forget(shared);
          std::mem::forget(gtk);
          let consumer = ctx.end_pass();
          renderer.forget(consumer); // unknown custom callee, not mem::forget
          Unrelated::default().finish(&mut value);
          // FrameTextures::default().finish(&mut out);
          let text = r#"std::mem::forget(ctx.end_pass());"#;
        }"""), [])

    def test_new_guard_fingerprints_count_duplicate_and_keep_existing_clear(self):
        old = """fn guard() {
          std::mem::forget(ctx.end_pass());
          FrameTextures::default().finish(&mut out);
          out.textures_delta.clear();
          return true;
        }"""
        current = old.replace("std::mem::forget(ctx.end_pass());", "// shifted\n std::mem::forget(ctx.end_pass()); std::mem::forget(ctx.end_pass());")
        a, b = findings(old), findings(current)
        self.assertEqual([f.code for f in a], ["explicit-discard", "temporary-frame-cache", "bare-clear"])
        self.assertEqual([f.key() for f in a], [b[0].key(), b[2].key(), b[3].key()])
        self.assertEqual(b[0].key(), b[1].key())

    def test_cli_changed_only_dedup_crlf_rename_hidden_untracked_and_same_fn(self):
        with tempfile.TemporaryDirectory(prefix="lint-changed-") as tmp:
            root = Path(tmp)
            f1 = root / FILE
            f2 = root / "apps/desktop/src/clean.rs"
            f1.parent.mkdir(parents=True)
            old1 = (
                "fn a() {\n"
                "    let helper = 1;\n"
                "    let keep = helper + 2;\n"
                "    ctx.run_ui(Default::default(), |_| {});\n"
                "}\n"
            )
            old2 = "fn ok() { let mut out = ctx.end_pass(); textures.finish(&mut out); }\n"
            f1.write_text(old1, encoding="utf-8")
            f2.write_text(old2, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env, stderr=subprocess.STDOUT).decode().strip()
            git("init", "-q")
            git("add", FILE, "apps/desktop/src/clean.rs")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture")
            base = git("rev-parse", "HEAD")

            # Requires full --base
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(root), "--changed-only"]), 2)
                self.assertEqual(lint.main(["--root", str(root), "--changed-only", "--base", base[:8]]), 2)
                self.assertEqual(lint.main(["--root", str(root), "--changed-only", "--base", "f" * 40]), 2)

            # Identical files -> 0 changed scanned, exit 0
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 0)
            self.assertIn("2 files compared; 0 changed scanned; 0 frame calls; 0 new violations", out.getvalue())

            # CRLF-only checkout difference -> deduplicated via blob_matches
            f1.write_bytes(old1.replace("\n", "\r\n").encode("utf-8"))
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 0)
            self.assertIn("2 files compared; 0 changed scanned; 0 frame calls; 0 new violations", out.getvalue())

            # Line shift only -> scanned, 0 new violations
            f1.write_text("// shifted\n" + old1, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 0)
            self.assertIn("2 files compared; 1 changed scanned; 1 frame calls; 0 new violations", out.getvalue())

            # Same-function duplicate new violation with CRLF + hidden assume-unchanged
            f1.write_bytes(
                old1.replace(
                    "    ctx.run_ui(Default::default(), |_| {});\n",
                    "    ctx.run_ui(Default::default(), |_| {});\n    ctx.run_ui(Default::default(), |_| {});\n",
                ).replace("\n", "\r\n").encode("utf-8")
            )
            git("update-index", "--assume-unchanged", FILE)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 1)
            self.assertIn("2 files compared; 1 changed scanned; 2 frame calls; 1 new violations", out.getvalue())
            git("update-index", "--no-assume-unchanged", FILE)
            f1.write_text(old1, encoding="utf-8")

            # Untracked file with violation
            untracked = f1.parent / "untracked.rs"
            untracked.write_text("fn u() { ctx.end_pass(); }\n", encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 1)
            self.assertIn("3 files compared; 1 changed scanned; 1 frame calls; 1 new violations", out.getvalue())
            untracked.unlink()

            # Renamed file with identical content -> 0 changed scanned, exit 0
            git("mv", FILE, "apps/desktop/src/moved.rs")
            moved = root / "apps/desktop/src/moved.rs"
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 0)
            self.assertIn("2 files compared; 0 changed scanned; 0 frame calls; 0 new violations", out.getvalue())

            # Renamed file with added new violation -> 1 changed scanned, 1 new violation
            moved.write_text(
                old1.replace(
                    "    ctx.run_ui(Default::default(), |_| {});\n",
                    "    ctx.run_ui(Default::default(), |_| {});\n    ctx.end_pass();\n",
                ),
                encoding="utf-8",
            )
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 1)
            self.assertIn("2 files compared; 1 changed scanned; 2 frame calls; 1 new violations", out.getvalue())

            # Broken syntax in changed file -> exit 2 (never green)
            moved.write_text("fn broken() { ctx.end_pass(); ", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 2)

    def test_cli_changed_only_empty_repo_and_subdir_fail(self):
        with tempfile.TemporaryDirectory(prefix="lint-empty-git-") as tmp:
            root = Path(tmp)
            (root / "README.md").write_text("empty\n", encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env, stderr=subprocess.STDOUT).decode().strip()
            git("init", "-q")
            git("add", "README.md")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "init")
            base = git("rev-parse", "HEAD")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(root), "--base", base, "--changed-only"]), 2)
            sub = root / "apps"
            sub.mkdir()
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(lint.main(["--root", str(sub), "--base", base, "--changed-only"]), 2)

    def test_m29rs_wrong_context_finish_frame(self):
        # (a) Exact template and proven-distinct Context variants.
        template = """fn demo() {
            let ctx = egui::Context::default();
            let other = egui::Context::default();
            let mut f = ctx.run_ui(input, paint);
            crate::test_textures::finish_frame(&other, &mut f);
        }"""
        fs = findings(template)
        self.assertEqual([(f.line, f.code) for f in fs], [(5, "wrong-context-finish")])
        self.assertIn("frame from ctx finished on other", fs[0].detail)

        for src in (
            # Inline producer + end_pass + bare imported finish_frame + clone of wrong ctx
            "use crate::test_textures::finish_frame; fn d() {"
            "let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.end_pass(); finish_frame(&other, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "crate::test_textures::finish_frame(&other, &mut ctx.run_ui(input, paint)); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let other_clone = other.clone(); let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&other_clone, &mut f); }",
            # Fresh local Context vs incoming parameter Context
            "fn d(ctx: &egui::Context) { let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&other, &mut f); }",
            "fn d(other: &egui::Context) { let ctx = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(other, &mut f); }",
            # Shadowing ctx with a brand-new Context::default() after producing f
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let ctx = egui::Context::default();"
            "crate::test_textures::finish_frame(&ctx, &mut f); }",
            # Alias move of frame before finishing on wrong Context
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let f = ctx.run_ui(input, paint); let mut moved = f;"
            "crate::test_textures::finish_frame(&other, &mut moved); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["wrong-context-finish"])

    def test_m29rs_mixed_frame_cache_same_context_and_shared_cache(self):
        # (b) Same Context finished via finish_frame then independent FrameTextures::default().
        template = """fn demo() {
            let ctx = egui::Context::default();
            let mut f = ctx.run_ui(input, paint);
            crate::test_textures::finish_frame(&ctx, &mut f);
            let mut cache = crate::test_textures::FrameTextures::default();
            let mut f2 = ctx.run_ui(input, paint);
            cache.finish(&mut f2);
        }"""
        fs = findings(template)
        self.assertEqual([(f.line, f.code) for f in fs], [(7, "mixed-frame-cache")])
        self.assertIn("mixed finish_frame and cache", fs[0].detail)

        for src in (
            # with_frame after finish_frame
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&ctx, &mut f);"
            "let mut cache = FrameTextures::default(); let mut f2 = ctx.end_pass();"
            "cache.with_frame(&mut f2, |_, _| {}); }",
            # Inline run_ui inside cache.finish after finish_frame
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&ctx, &mut f);"
            "let mut cache = FrameTextures::default(); cache.finish(&mut ctx.run_ui(input, paint)); }",
            # Reverse order: explicit cache first, then finish_frame
            "fn d() { let ctx = egui::Context::default(); let mut cache = FrameTextures::default();"
            "let mut f1 = ctx.run_ui(input, paint); cache.finish(&mut f1);"
            "let mut f2 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f2); }",
            # Reassigned frame variable
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&ctx, &mut f);"
            "let mut cache = FrameTextures::default(); f = ctx.run_ui(input, paint); cache.finish(&mut f); }",
            # Same Context through Context::clone() mixed with explicit cache
            "fn d() { let ctx = egui::Context::default(); let clone = ctx.clone();"
            "let mut f1 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f1);"
            "let mut cache = FrameTextures::default(); let mut f2 = clone.run_ui(input, paint);"
            "cache.finish(&mut f2); }",
            # Two distinct explicit FrameTextures::default() caches on the same Context
            "fn d() { let ctx = egui::Context::default();"
            "let mut c1 = FrameTextures::default(); let mut f1 = ctx.run_ui(input, paint); c1.finish(&mut f1);"
            "let mut c2 = FrameTextures::default(); let mut f2 = ctx.run_ui(input, paint); c2.finish(&mut f2); }",
            # One explicit FrameTextures cache shared across two independent Context::default() instances
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut cache = FrameTextures::default();"
            "let mut f1 = ctx.run_ui(input, paint); cache.finish(&mut f1);"
            "let mut f2 = other.run_ui(input, paint); cache.finish(&mut f2); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["mixed-frame-cache"])

    def test_m29rs_finish_frame_reentry_direct_and_indirect(self):
        # (c) finish_frame reenters data_mut on the same Context inside a lock callback.
        template = """fn demo() {
            let ctx = egui::Context::default();
            let mut f = ctx.run_ui(input, paint);
            ctx.data_mut(|x| crate::test_textures::finish_frame(&ctx, &mut f));
        }"""
        fs = findings(template)
        self.assertEqual([(f.line, f.code) for f in fs], [(4, "finish-frame-reentry")])
        self.assertEqual(fs[0].detail, "ctx.data_mut(...) -> finish_frame(ctx, ...)")

        for src in (
            # Block closure, mut param, typed param, wildcard param, reader callbacks, other writers
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|mut x| { crate::test_textures::finish_frame(&ctx, &mut f); }); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|x: &mut egui::util::IdTypeMap| crate::test_textures::finish_frame(&ctx, &mut f)); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.memory_mut(|_| crate::test_textures::finish_frame(&ctx, &mut f)); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data(|_| crate::test_textures::finish_frame(&ctx, &mut f)); }",
            # Bare imported finish_frame and ui.ctx() / ui.data_mut
            "use crate::test_textures::finish_frame; fn d(ctx: &egui::Context, f: &mut egui::FullOutput) {"
            "ctx.input(|_| finish_frame(ctx, f)); }",
            "use egui::Ui; fn d(ui: &Ui, f: &mut egui::FullOutput) {"
            "ui.ctx().data_mut(|_| crate::test_textures::finish_frame(ui.ctx(), f)); }",
            "use egui::Ui; fn d(ui: &Ui, f: &mut egui::FullOutput) {"
            "ui.data_mut(|_| crate::test_textures::finish_frame(ui.ctx(), f)); }",
            # Same-file indirect helper calling finish_frame
            "fn flush(ctx: &egui::Context, f: &mut egui::FullOutput) {"
            "crate::test_textures::finish_frame(ctx, f); }"
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|_| flush(&ctx, &mut f)); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["finish-frame-reentry"])

        # Qualified test_textures::finish_frame without run_ui/end_pass still triggers HINT scan.
        found, frames = lint.scan_text(
            FILE,
            "fn d(ctx: &egui::Context, f: &mut egui::FullOutput) {"
            "ctx.data_mut(|_| crate::test_textures::finish_frame(ctx, f)); }",
        )
        self.assertEqual(([f.code for f in found], frames), (["finish-frame-reentry"], 0))

    def test_m29rs_unconsumed_clone_before_finish(self):
        # (d) Cloning FullOutput or TexturesDelta before consuming original leaves an unconsumed copy.
        template_full = """fn demo() {
            let ctx = egui::Context::default();
            let mut f = ctx.run_ui(input, paint);
            let b = f.clone();
            crate::test_textures::finish_frame(&ctx, &mut f);
        }"""
        template_delta = """fn demo() {
            let ctx = egui::Context::default();
            let mut f = ctx.run_ui(input, paint);
            let bad = f.textures_delta.clone();
            crate::test_textures::finish_frame(&ctx, &mut f);
        }"""
        self.assertEqual([(f.line, f.code) for f in findings(template_full)], [(4, "unconsumed-clone")])
        self.assertEqual([(f.line, f.code) for f in findings(template_delta)], [(4, "unconsumed-clone")])

        for src in (
            # Shapes-only use of cloned FullOutput, explicit discard, wildcard, statement, qualified Clone
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let b = f.clone(); crate::test_textures::finish_frame(&ctx, &mut f); assert!(!b.shapes.is_empty()); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let _ = f.clone(); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "drop(f.clone()); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "std::mem::forget(f.clone()); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let shapes = f.clone().shapes; crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let _ = f.textures_delta.clone(); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "drop(f.textures_delta.clone()); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let mut bad = f.textures_delta.clone(); bad.clear(); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let b = egui::FullOutput::clone(&f); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let bad = egui::TexturesDelta::clone(&f.textures_delta); crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let f = ctx.run_ui(input, paint);"
            "let mut alias = f; let b = alias.clone(); crate::test_textures::finish_frame(&ctx, &mut alias); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["unconsumed-clone"])

        combined = (
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let b = f.clone(); assert!(!b.shapes.is_empty()); crate::test_textures::finish_frame(&ctx, &mut f); }"
        )
        self.assertEqual(sorted(codes(combined)), ["panic-before-finish", "unconsumed-clone"])

    def test_m29rs_negative_controls_no_false_positives(self):
        controls = [
            # Legal Context::clone() across run_ui / finish_frame / FrameTextures
            "fn d() { let ctx = egui::Context::default(); let c = ctx.clone();"
            "let mut f1 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&c, &mut f1);"
            "let mut f2 = c.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f2); }",
            "fn d() { let ctx = egui::Context::default(); let c = egui::Context::clone(&ctx);"
            "let mut f1 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx.clone(), &mut f1);"
            "let mut f2 = c.run_ui(input, paint); crate::test_textures::finish_frame(&c, &mut f2); }",
            "fn d() { let ctx = egui::Context::default(); let c = ctx.clone();"
            "let mut cache = FrameTextures::default();"
            "let mut f1 = ctx.run_ui(input, paint); cache.finish(&mut f1);"
            "let mut f2 = c.run_ui(input, paint); cache.finish(&mut f2); }",
            # Shadowing and fresh ctx
            "fn d() { let ctx = egui::Context::default();"
            "let mut f1 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f1);"
            "let ctx = egui::Context::default(); let mut cache = FrameTextures::default();"
            "let mut f2 = ctx.run_ui(input, paint); cache.finish(&mut f2); }",
            "fn d() { let mut ctx = egui::Context::default();"
            "let mut f1 = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f1);"
            "ctx = egui::Context::default(); let mut cache = FrameTextures::default();"
            "let mut f2 = ctx.run_ui(input, paint); cache.finish(&mut f2); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|ctx| crate::test_textures::finish_frame(&ctx, &mut f)); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint);"
            "{ let other = ctx.clone(); crate::test_textures::finish_frame(&other, &mut f); } }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f);"
            "with_other_ctx(|ctx| { let mut cache = FrameTextures::default();"
            "let mut f2 = ctx.run_ui(input, paint); cache.finish(&mut f2); }); }",
            # Different Context inside data_mut callback, deferred closure, and post-callback finish
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = other.run_ui(input, paint);"
            "ctx.data_mut(|_| crate::test_textures::finish_frame(&other, &mut f)); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|_| later(|| crate::test_textures::finish_frame(&ctx, &mut f))); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "ctx.data_mut(|d| d.insert_temp(key, 1)); crate::test_textures::finish_frame(&ctx, &mut f); }",
            # Clone AFTER consumption, non-delta field clone, and consumed/transferred clones
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&ctx, &mut f);"
            "let b = f.clone(); let ok = f.textures_delta.clone(); let _ = (b, ok); }",
            "fn d() { let ctx = egui::Context::default(); let mut cache = FrameTextures::default();"
            "let mut f = ctx.run_ui(input, paint); cache.finish(&mut f); let b = f.clone(); let _ = b; }",
            "fn d() { let ctx = egui::Context::default(); let mut cache = FrameTextures::default();"
            "let mut f = ctx.run_ui(input, paint); cache.with_frame(&mut f, |_, _| {}); let b = f.clone(); let _ = b; }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let shapes = f.shapes.clone(); crate::test_textures::finish_frame(&ctx, &mut f); let _ = shapes; }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let mut b = f.clone(); crate::test_textures::finish_frame(&ctx, &mut f);"
            "let mut cache = FrameTextures::default(); cache.finish(&mut b); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "let delta = f.textures_delta.clone(); renderer.upload(delta);"
            "crate::test_textures::finish_frame(&ctx, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut f = ctx.run_ui(input, paint);"
            "renderer.submit(f.clone()); crate::test_textures::finish_frame(&ctx, &mut f); }",
            # Explicit two caches for two independent Contexts (and finish_frame + cache on distinct Contexts)
            "fn d() { let ctx1 = egui::Context::default(); let ctx2 = egui::Context::default();"
            "let mut c1 = FrameTextures::default(); let mut c2 = FrameTextures::default();"
            "let mut f1 = ctx1.run_ui(input, paint); c1.finish(&mut f1);"
            "let mut f2 = ctx2.run_ui(input, paint); c2.finish(&mut f2); }",
            "fn d() { let ctx1 = egui::Context::default(); let ctx2 = egui::Context::default();"
            "let mut f1 = ctx1.run_ui(input, paint); crate::test_textures::finish_frame(&ctx1, &mut f1);"
            "let mut c2 = FrameTextures::default();"
            "let mut f2 = ctx2.run_ui(input, paint); c2.finish(&mut f2); }",
            # Mutually exclusive branches & early return
            "fn d(use_cache: bool) { let ctx = egui::Context::default();"
            "if use_cache { let mut c = FrameTextures::default(); let mut f = ctx.run_ui(input, paint); c.finish(&mut f); }"
            "else { let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f); } }",
            "fn d(mode: u8) { let ctx = egui::Context::default(); let mut c = FrameTextures::default();"
            "match mode { 0 => { let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f); }"
            "_ => { let mut f = ctx.run_ui(input, paint); c.finish(&mut f); } } }",
            "fn d(early: bool) { let ctx = egui::Context::default();"
            "if early { let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f); return; }"
            "let mut c = FrameTextures::default(); let mut f2 = ctx.run_ui(input, paint); c.finish(&mut f2); }",
            # Unproved aliases / foreign finish_frame / foreign Context / swap / macros
            "fn d(a: &egui::Context, b: &egui::Context) { let mut f = a.run_ui(input, paint);"
            "crate::test_textures::finish_frame(b, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let alias: egui::Context = clone_helper(&ctx);"
            "let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&alias, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let mut c1 = FrameTextures::default();"
            "let mut c2 = FrameTextures::default(); let mut f1 = ctx.run_ui(input, paint); c1.finish(&mut f1);"
            "std::mem::swap(&mut c1, &mut c2); let mut f2 = ctx.run_ui(input, paint); c2.finish(&mut f2); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint); odin_boot_net::finish_frame(&other, &mut f); }",
            "fn d(ctx: &egui::Context, n: &mut usize) { ctx.data_mut(|_| finish_frame(ctx, n)); }",
            "use foreign::Context; fn d() { let ctx = Context::default(); let other = Context::default();"
            "let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&other, &mut f); }",
            "fn d() { let ctx = egui::Context::default(); let other = egui::Context::default();"
            "let mut f = ctx.run_ui(input, paint); crate::test_textures::finish_frame(&ctx, &mut f);"
            "quote!(crate::test_textures::finish_frame(&other, &mut f)); }",
        ]
        for src in controls:
            with self.subTest(src=src):
                self.assertEqual(codes(src), [])

    def test_m29rs_cli_base_delta_and_fingerprint_stability(self):
        old = (
            "fn base_cases() {\n"
            "    let ctx = egui::Context::default();\n"
            "    let other = egui::Context::default();\n"
            "    let mut f = ctx.run_ui(input, paint);\n"
            "    crate::test_textures::finish_frame(&other, &mut f);\n"
            "    ctx.end_pass();\n"
            "}\n"
        )
        with tempfile.TemporaryDirectory(prefix="m29rs-delta-") as tmp:
            root = Path(tmp)
            f = root / FILE
            f.parent.mkdir(parents=True)
            f.write_text(old, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env).decode().strip()
            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "base")
            args = ["--root", str(root), "--base", git("rev-parse", "HEAD"), "--changed-only"]
            # Line shift only -> 0 new violations
            f.write_text("// shifted\n" + old, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(args), 0)
            self.assertIn("0 new violations", out.getvalue())
            # Add new (b) + (c) + (d) violations -> 3 new violations
            added_src = old.replace(
                "    ctx.end_pass();\n",
                "    ctx.end_pass();\n"
                "    let mut g = ctx.run_ui(input, paint);\n"
                "    let b = g.clone();\n"
                "    ctx.data_mut(|_| crate::test_textures::finish_frame(&ctx, &mut g));\n"
                "    let mut cache = FrameTextures::default();\n"
                "    let mut h = ctx.run_ui(input, paint);\n"
                "    cache.finish(&mut h);\n",
            )
            f.write_text(added_src, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(args), 1)
            text = out.getvalue()
            self.assertIn("3 new violations", text)
            self.assertIn("unconsumed-clone", text)
            self.assertIn("finish-frame-reentry", text)
            self.assertIn("mixed-frame-cache", text)
            # Full scan still reports original debt (wrong-context-finish + discarded-call) too.
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
            full_text = out.getvalue()
            self.assertIn("wrong-context-finish", full_text)
            self.assertIn("discarded-call", full_text)

    def test_m29ry_assert_and_panic_before_finish_reproducer_and_variants(self):
        # Exact reproducer missed by 9f229af6f: epaint::TexturesDelta::drop
        # debug_asserts on nonempty delta during unwind -> double panic abort.
        repro = """fn repro() {
            let mut out = ctx.run_ui(input, paint);
            assert!(!out.shapes.is_empty());
            crate::test_textures::finish_frame(&ctx, &mut out);
        }"""
        fs = findings(repro)
        self.assertEqual([(f.line, f.code) for f in fs], [(3, "panic-before-finish")])
        self.assertIn("assert! before finish_frame", fs[0].detail)
        self.assertIn("finish the frame first", lint.REASONS[fs[0].code])
        self.assertIn("with_frame", lint.REASONS[fs[0].code])

        # Raw textures_delta assertion before finish / with_frame directs to with_frame.
        raw_delta = """fn raw_delta() {
            let mut out = ctx.run_ui(input, paint);
            assert!(out.textures_delta.set.iter().any(|(u, _)| *u == id));
            textures.with_frame(&mut out, |frame, _| {
                assert!(frame.image(id).is_some());
            });
        }"""
        rfs = findings(raw_delta)
        self.assertEqual([(f.line, f.code) for f in rfs], [(3, "panic-before-finish")])
        self.assertIn("out.textures_delta", rfs[0].detail)
        self.assertIn("move raw texture assertion into with_frame", rfs[0].detail)

        for src in (
            "fn d() { let mut out = ctx.end_pass(); assert_eq!(a, b); textures.finish(&mut out); }",
            "fn d() { let mut out = ctx.end_pass(); assert_ne!(a, b); self.textures.finish(&mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); debug_assert!(ok); finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); debug_assert_eq!(a, b); finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); debug_assert_ne!(a, b); finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); std::assert!(ok); finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if bad { panic!(\"boom\"); } finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if bad { core::unreachable!(); } textures.finish(&mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if bad { unimplemented!(); } textures.finish(&mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if bad { todo!(); } textures.finish(&mut out); }",
            "fn d() { let out = ctx.run_ui(i, p); let mut moved = out; assert!(ok); finish_frame(&ctx, &mut moved); }",
            "fn d() { let mut out = ctx.end_pass(); finish_frame(&ctx, &mut out); out = ctx.end_pass(); assert!(ok); finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); #[cfg(test)] { assert!(ok); } finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if cond { assert!(ok); finish_frame(&ctx, &mut out); } else { finish_frame(&ctx, &mut out); } }",
            "fn d() { let mut out = ctx.run_ui(i, p); if a || b { assert!(ok); } finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); match k { | A | B => { assert!(ok); } _ => {} } finish_frame(&ctx, &mut out); }",
            "fn d() { let mut out = ctx.run_ui(i, p); if bad { return; } finish_frame(&ctx, &mut out); }",
            "fn d() -> Option<()> { let mut out = ctx.run_ui(i, p); let _ = maybe()?; finish_frame(&ctx, &mut out); Some(()) }",
            "fn d() { for _ in 0..2 { let mut out = ctx.run_ui(i, p); if skip { continue; } finish_frame(&ctx, &mut out); } }",
            "fn d() { for _ in 0..2 { let mut out = ctx.run_ui(i, p); if stop { break; } finish_frame(&ctx, &mut out); } }",
            "fn d() { let mut f1 = ctx.end_pass(); let mut f2 = ctx.end_pass(); assert!(ok); finish_frame(&ctx, &mut f1); finish_frame(&ctx, &mut f2); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["panic-before-finish"])

    def test_m29ry_unwrap_and_expect_in_assignments_before_finish(self):
        # Assignments using unwrap/expect before finish/with_frame must report
        # exact line once per statement while skipping deferred closures.
        media_like = """fn media() {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(!cache.poll_checked(ui.ctx(), |k| k == &new));
            });
            let id = cache.get_or_request(&new, |_| panic!("decoded again")).texture().unwrap().0;
            assert!(out.textures_delta.set.iter().any(|(u, _)| *u == id));
            textures.with_frame(&mut out, |frame, _| {
                assert_eq!(frame.image(id).unwrap().pixels[0], Color32::BLUE);
            });
        }"""
        fs = findings(media_like)
        self.assertEqual([(f.line, f.code) for f in fs], [(5, "panic-before-finish"), (6, "panic-before-finish")])
        self.assertIn(".unwrap()", fs[0].detail)
        self.assertIn("out.textures_delta", fs[1].detail)

        chained = """fn chained() {
            let mut out = ctx.run_ui(raw, |ui| paint(ui));
            let gid = ctx.data(|d| d.get_temp::<State>(k)).unwrap().geometry.unwrap();
            let found = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) => Some(t),
                _ => None,
            }).expect("painted full action");
            assert!(ca.0.lock().unwrap().entries.is_empty());
            let _ = res.unwrap_err();
            let _ = res.expect_err("err");
            textures.finish(&mut out);
        }"""
        cfs = findings(chained)
        self.assertEqual(
            [(f.line, f.code) for f in cfs],
            [
                (3, "panic-before-finish"),
                (7, "panic-before-finish"),
                (8, "panic-before-finish"),
                (9, "panic-before-finish"),
                (10, "panic-before-finish"),
            ],
        )
        self.assertIn(".unwrap()", cfs[0].detail)
        self.assertIn(".expect()", cfs[1].detail)
        self.assertIn("assert!", cfs[2].detail)

    def test_m29ry_valid_order_with_frame_and_negative_controls(self):
        controls = [
            # Normal order: consume first, then assert / unwrap / expect
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "crate::test_textures::finish_frame(&ctx, &mut out);"
            "assert!(!out.shapes.is_empty()); let _ = opt.unwrap(); let _ = opt.expect(\"ok\"); }",
            "fn ok() { let mut out = ctx.end_pass(); textures.finish(&mut out); assert!(!out.shapes.is_empty()); }",
            # Snapshot non-panicking bool before finish, assert after finish (test_textures.rs pattern)
            "fn ok() { let mut first = ctx.run_ui(raw_input(), |ui| paint(ui));"
            "let actual_full = first.textures_delta.set.contains_key(&id);"
            "finish_frame(&ctx, &mut first); assert!(actual_full); }",
            # Pixel / raw-texture callback positive example protected by with_frame
            "fn ok() { let mut out = ctx.run_ui(input, |ui| paint(ui));"
            "textures.with_frame(&mut out, |frame, output| {"
            "assert!(output.textures_delta.set.contains_key(&id));"
            "let img = frame.image(id).expect(\"uploaded\");"
            "assert_eq!(img.pixels[0], Color32::BLUE);"
            "assert!(!output.shapes.is_empty()); }); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "let pixel = textures.with_frame(&mut out, |frame, _| frame.image(id).cloned()).unwrap();"
            "assert_eq!(pixel.size, [2, 2]); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "assert_eq!(textures.with_frame(&mut out, |frame, _| frame.image(id).is_some()), true); }",
            # Assertions / panics / unwraps INSIDE run_ui paint callback
            "fn ok() { let mut out = ctx.run_ui(input, |ui| {"
            "assert!(ui.is_enabled()); let _ = opt.unwrap(); if false { panic!(\"paint\"); }"
            "}); crate::test_textures::finish_frame(&ctx, &mut out); }",
            # Unexecuted closures / lambdas / async blocks / nested fn / macros before finish
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "let deferred = || { assert!(!out.shapes.is_empty()); panic!(\"later\"); };"
            "let expr_cb = |x: Option<i32>| x.unwrap();"
            "let typed_cb = move |x: Option<i32>| -> i32 { x.expect(\"later\") };"
            "let mapped = items.iter().map(|it| it.unwrap());"
            "let fallback = opt.unwrap_or_else(|| panic!(\"lazy\"));"
            "let def = opt.unwrap_or_default();"
            "let fut = async move { assert!(true); let _ = fallible()?; };"
            "fn helper() { assert!(false); panic!(); }"
            "quote!(assert!(!out.shapes.is_empty()));"
            "crate::test_textures::finish_frame(&ctx, &mut out); let _ = (deferred, expr_cb, typed_cb, mapped, fallback, def, fut); }",
            # Inner loop continue / break does not exit out's scope
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "for shape in &out.shapes { if skip(shape) { continue; } if stop(shape) { break; } }"
            "crate::test_textures::finish_frame(&ctx, &mut out); }",
            # Branch-local finish before branch-local assert / return
            "fn ok(cond: bool) { let mut out = ctx.run_ui(input, paint);"
            "if cond { finish_frame(&ctx, &mut out); assert!(!out.shapes.is_empty()); return; }"
            "finish_frame(&ctx, &mut out); assert!(!out.shapes.is_empty()); }",
            # catch_unwind wrapping finish_frame (test_textures.rs pattern)
            "fn ok() { let mut late = ctx.run_ui(raw_input(), |_| {});"
            "late.textures_delta.push(id, delta);"
            "let p = catch_unwind(AssertUnwindSafe(|| { finish_frame(&clone, &mut late); })).expect_err(\"fail\");"
            "assert!(!p.is_null()); }",
            # Non-panicking syntax with ?Sized, *const, 'static before finish
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "fn check<T: ?Sized>(_: &T) {} let _p: *const u8 = std::ptr::null(); let _s: &'static str = \"x\";"
            "finish_frame(&ctx, &mut out); }",
            # Legitimate real renderer ownership transfers, now in safe order.
            "fn ok() { let out = ctx.run_ui(input, paint); renderer.submit(out); assert!(ready); }",
            "fn ok() -> egui::FullOutput { assert!(ready); let out = ctx.end_pass(); return out; }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); let atlas = Atlas::from_delta(&mut out.textures_delta); let _ = opt.unwrap(); let _ = atlas; }",
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "let sets = std::mem::take(&mut out.textures_delta.set);"
            "let frees = std::mem::take(&mut out.textures_delta.free); apply(sets, frees); assert!(ok); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); apply_hero_texture_frame(&mut out, &mut textures); assert!(ok); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint);"
            "renderer.upload(std::mem::take(&mut out.textures_delta));"
            "assert!(!out.shapes.is_empty()); textures.finish(&mut out); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); odin_boot_net::finish_frame(&other, &mut out); assert!(ok); }",
        ]
        for src in controls:
            with self.subTest(src=src):
                self.assertEqual(codes(src), [])

    def test_m32j_partial_if_checks_either_arm_at_its_original_line(self):
        start = "fn sample(active: bool) {\n let c=egui::Context::default();\n let mut o=c.run_ui(raw,|ui|{});\n"
        finish = "crate::test_textures::finish_frame(&c, &mut o);"
        read = "let _ = &o.shapes;"
        for arms, missing in [
            ("if active {" + finish + "}", "false"),
            ("if active {" + finish + "} else {" + read + "}", "false"),
            ("if active {" + read + "} else {" + finish + "}", "true"),
            ("if !active { textures.with_frame(&mut o, |frame, output| sample(frame, output)); }", "false"),
            ("if active { textures.finish(&mut o); }", "false"),
            ("if settings.enabled() { textures.finish(&mut o); }", "false"),
        ]:
            with self.subTest(arms=arms):
                src = start + arms + "}"
                fs = findings(src)
                self.assertEqual([(f.path, f.line, f.code) for f in fs], [(FILE, 4, "unguarded-frame-path")])
                self.assertIn(missing + " path", fs[0].detail)
                shifted = findings("// shifted\n" + src)
                self.assertEqual((shifted[0].line, shifted[0].key()), (5, fs[0].key()))

    def test_m32j_full_branches_real_handoffs_and_fallbacks(self):
        prefix = "fn sample(active: bool) { let c=egui::Context::default(); let mut o=c.end_pass();"
        guard = "finish_frame(&c, &mut o);"
        for tail in [
            "if active {" + guard + "} else {" + guard + "}",
            "if active {" + guard + "} else {renderer.submit(o);}",
            "if active {return o;} else {" + guard + "}",
            "if active {" + guard + " return; }" + guard,
            "if active {inspect(&o.shapes);} " + guard,
            "if true {" + guard + "}",
            "if active == active {" + guard + "}",
            "if active {" + guard + "} else {std::process::exit(0);}",
            "if !o.textures_delta.is_empty() {" + guard + "}",
            "let pending = !o.textures_delta.is_empty(); if pending {" + guard + "}",
            "let _guard = FinalizeOnDrop::new(&mut o);",
            "textures.with_frame(&mut o, |frame, output| { assert!(frame.image(id).is_some()); });",
        ]:
            with self.subTest(tail=tail):
                self.assertEqual(codes(prefix + tail + "}"), [])
        self.assertEqual(codes("fn many() { for input in cases { let c=egui::Context::default();"
                               "let mut tex=FrameTextures::default(); let mut o=c.run_ui(input, paint);"
                               "tex.with_frame(&mut o, |frame, _| sample(frame)); } }"), [])

    def test_m32j_defined_closure_is_not_evidence_of_execution(self):
        prefix = "fn sample() {\n let mut o=ctx.end_pass();\n"
        for body in [
            "let unused = || {finish_frame(&ctx,&mut o);};",
            "let unused = move || finish_frame(&ctx,&mut o);",
            "let mut unused = |x: i32| -> () {textures.finish(&mut o);};",
            "let _ = || {textures.with_frame(&mut o, |frame, _| sample(frame));};",
        ]:
            with self.subTest(body=body):
                self.assertEqual([(f.line, f.code) for f in findings(prefix + body + "}")],
                                 [(2, "unconsumed-output")])
        for tail in [
            "let mut consume=||{finish_frame(&ctx,&mut o);}; consume();",
            "let consume=move || finish_frame(&ctx,&mut o); dispatch(consume);",
            "catch_unwind(AssertUnwindSafe(|| {finish_frame(&ctx,&mut o);}));",
            "let _guard=scopeguard::guard((), |_| {finish_frame(&ctx,&mut o);});",
            "let unused=||{textures.finish(&mut o);}; finish_frame(&ctx,&mut o);",
        ]:
            with self.subTest(tail=tail):
                self.assertEqual(codes(prefix + tail + "}"), [])

    def test_m32j_pre_finish_index_and_nonpanicking_reads(self):
        prefix = "fn sample() {\n let mut o=ctx.run_ui(raw, paint);\n"
        guard = "finish_frame(&ctx,&mut o);"
        for read in ["let first=o.shapes[0].clone();", "let first = &o.shapes[i];"]:
            fs = findings(prefix + read + "\n" + guard + "}")
            self.assertEqual([(f.line, f.code) for f in fs], [(3, "panic-before-finish")])
            self.assertIn("index into o.shapes", fs[0].detail)
        for tail in [
            guard + "let first=o.shapes[0].clone();",
            "let first=o.shapes.get(0); let other=o.shapes.first();" + guard,
            "if !o.shapes.is_empty() {let first=o.shapes[0].clone();}" + guard,
            "let safe=!o.shapes.is_empty() && predicate(&o.shapes[0]);" + guard,
            "let later=||{let first=o.shapes[0].clone();};" + guard,
            "let first=another.shapes[0].clone();" + guard,
            "let all=&o.shapes[..]; let empty=&o.shapes[0..0];" + guard,
            "textures.with_frame(&mut o, |_, output| {let first=output.shapes[0].clone();});",
        ]:
            with self.subTest(tail=tail):
                self.assertEqual(codes(prefix + tail + "}"), [])

    def test_m32j_pre_finish_viewport_index_in_repaint_samples(self):
        prefix = "fn sample() {\n let mut out=ctx.run_ui(raw, paint);\n"
        guard = "crate::test_textures::finish_frame(&ctx, &mut out);"
        root = "out.viewport_output[&egui::ViewportId::ROOT].repaint_delay"
        for stmt in [f"let delay = {root};", f"last_delay = {root};", "let borrowed = &out.viewport_output[&id];"]:
            with self.subTest(stmt=stmt):
                fs = findings(prefix + stmt + "\n" + guard + "}")
                self.assertEqual([(f.line, f.code) for f in fs], [(3, "panic-before-finish")])
                self.assertIn("index into out.viewport_output", fs[0].detail)
        for tail in [
            guard + "let delay = " + root + ";",
            "let optional = out.viewport_output.get(&id);" + guard,
            "if out.viewport_output.contains_key(&id) {let delay=out.viewport_output[&id].repaint_delay;}" + guard,
            "let unrelated = other.viewport_output[&id].repaint_delay;" + guard,
            "textures.with_frame(&mut out, |_, output| {let delay=output.viewport_output[&id].repaint_delay;});",
        ]:
            with self.subTest(tail=tail):
                self.assertEqual(codes(prefix + tail + "}"), [])

    def test_m32j_changed_file_cli_reports_and_clears_new_paths(self):
        # Unlike a clean real checkout, this exercises a nonempty changed-only
        # scan with the new diagnostics present, then fixed at the same base.
        def rust(name, tail):
            return "fn " + name + "() {\n let mut o = ctx.end_pass();\n " + tail + "\n}\n"

        finish = "finish_frame(&ctx, &mut o);"
        good = rust("baseline", finish)
        with tempfile.TemporaryDirectory(prefix="m32j-path-cli-") as tmp:
            root = Path(tmp)
            src = root / FILE
            src.parent.mkdir(parents=True)
            src.write_text(good, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

            def git(*args):
                return subprocess.check_output(["git", "-C", tmp, *args], env=env).decode().strip()

            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "base")
            args = ["--root", tmp, "--base", git("rev-parse", "HEAD"), "--changed-only"]
            bad = (good + rust("branch", "if active {" + finish + "}")
                   + rust("closure", "let deferred = || {" + finish + "};")
                   + rust("index", "let x = o.shapes[0].clone(); " + finish))
            src.write_text(bad, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as log:
                self.assertEqual(lint.main(args), 1)
            for line, code in [(7, "unguarded-frame-path"), (10, "unconsumed-output"), (15, "panic-before-finish")]:
                self.assertIn(f"{FILE}:{line}: {code}:", log.getvalue())
            self.assertIn("1 changed scanned; 4 frame calls; 3 new violations", log.getvalue())
            src.write_text(good + rust("repaired", finish + " let x = o.shapes[0].clone();"), encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as log:
                self.assertEqual(lint.main(args), 0)
            self.assertIn("1 changed scanned; 2 frame calls; 0 new violations", log.getvalue())


    def test_m32x_previous_unsafe_handoff_controls_are_positive(self):
        for src in [
            # All six were prior false negatives: real transfer after risky operation.
            "fn ok() { let out = ctx.run_ui(input, paint); assert!(!out.shapes.is_empty()); renderer.submit(out); }",
            "fn ok() -> egui::FullOutput { let out = ctx.end_pass(); assert!(ready); return out; }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); let _ = opt.unwrap(); let atlas = Atlas::from_delta(&mut out.textures_delta); let _ = atlas; }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); assert!(ok);"
            "let sets = std::mem::take(&mut out.textures_delta.set);"
            "let frees = std::mem::take(&mut out.textures_delta.free); apply(sets, frees); }",
            "fn ok() { let mut out = ctx.run_ui(input, paint); assert!(ok); apply_hero_texture_frame(&mut out, &mut textures); }",

            "fn ok() { let mut out = ctx.run_ui(input, paint); assert!(ok); odin_boot_net::finish_frame(&other, &mut out); }",
        ]:
            with self.subTest(src=src):
                self.assertEqual(codes(src), ["panic-before-finish"])

    def test_m32x_real_consumer_escape_windows(self):
        # Frozen e039c70b8: footer, QAM rasterizer, custom hero clip.
        fixtures = [
            ("fn footer() -> Result<(), Error> {\n"
             "let mut out = footer_ctx.run_ui(input, paint);\n"
             "if out.pixels_per_point != canvas.dpr { return Err(error); }\n"
             "let atlas = TexturePixels::from_delta(&mut out.textures_delta)?;\n"
             "raster(out.shapes, &atlas); Ok(()) }", 3),
            ("fn qam() {\nlet mut out = ctx.run_ui(input, paint);\n"
             "assert!(!out.shapes.is_empty());\n"
             "let atlas = Atlas::from_delta(&mut out.textures_delta);\n"
             "raster(out.shapes, &atlas); }", 3),
            ("#[test] fn custom_hero() {\nlet mut output = ctx.run_ui(input,paint);\n"
             "let (art, index, pts) = result.unwrap();\n"
             "let sets = std::mem::take(&mut output.textures_delta.set);\n"
             "let frees = std::mem::take(&mut output.textures_delta.free);\n"
             "for (id, deltas) in sets { upload(id,deltas); }\n"
             "for id in frees { resident.remove(&id); } }", 3),
            ("fn sample() {\n let mut o = ctx.end_pass();\n"
             "let first = o.shapes[0].clone();\n"
             "renderer.upload(&mut o.textures_delta); }", 3),
            ("fn cond() {\nlet mut o=ctx.end_pass();\n"
             "if o.shapes[0].visible() { inspect(); }\n"
             "renderer.upload(&mut o.textures_delta); }", 3),
            ("fn split() {\nlet mut o=ctx.end_pass();\n"
             "if active { let sets=std::mem::take(&mut o.textures_delta.set); upload(sets); }\n"
             "let frees=std::mem::take(&mut o.textures_delta.free); release(frees); }", 3),
            ("fn sample() {\nlet mut o = ctx.end_pass();\n"
             "if active { renderer.upload(&mut o.textures_delta); }\n}", 3),
            ("fn sample() {\nlet mut o = ctx.end_pass();\n"
             "let sets = std::mem::take(&mut o.textures_delta.set);\n"
             "assert!(ready);\n"
             "let frees = std::mem::take(&mut o.textures_delta.free);\n"
             "renderer.apply_parts(sets,frees); }", 4),
        ]
        for src, line in fixtures:
            with self.subTest(src=src):
                fs = findings(src)
                self.assertIn((line, "unguarded-frame-path" if
                               "if active" in src else "panic-before-finish"),
                              [(f.line, f.code) for f in fs])

    def test_m32x_private_discard_and_test_lifecycle_copies(self):
        fixtures = [
            ("fn bypass(delta: &mut egui::TexturesDelta) { delta.clear(); }",
             "private-delta-clear"),
            ("fn bypass(d: &mut TexturesDelta) { let n=d.set.len(); "
             "assert!(n>0); d.clear(); }", "private-delta-clear"),
            ("#[test] fn sample() { let mut o=ctx.end_pass();"
             "let sets=std::mem::take(&mut o.textures_delta.set);"
             "let frees=std::mem::take(&mut o.textures_delta.free);"
             "for s in sets { inspect(s); } for f in frees { inspect(f); } }",
             "manual-test-delta"),
            ("#[cfg(test)] mod inner { fn draw() { let mut o=ctx.end_pass();"
             "for s in o.textures_delta.set.drain() { inspect(s); }"
             "for f in o.textures_delta.free.drain(..) { inspect(f); } }}",
             "manual-test-delta"),
        ]
        for src, code in fixtures:
            with self.subTest(src=src):
                self.assertIn(code, codes(src))

    def test_m32x_real_transfer_and_guard_controls(self):
        for src in [
            "fn footer() { let mut out=ctx.end_pass(); let atlas=Atlas::from_delta(&mut out.textures_delta); assert!(ready); raster(out.shapes,&atlas); }",
            "fn qam() { let mut o=ctx.end_pass(); if active { renderer.upload(&mut o.textures_delta); } else { renderer.upload(&mut o.textures_delta); } }",
            "fn decode(delta: &mut egui::TexturesDelta) { for (id,patches) in &delta.set { for patch in patches { decode(id,patch.image); } } delta.clear(); }",
            "#[test] fn test() { let mut o=ctx.end_pass(); textures.with_frame(&mut o, |frame,output| { assert!(frame.image(id).is_some()); let x=output.shapes[0].clone(); }); }",
            "fn renderer_ingest() { let mut o=ctx.end_pass(); let sets=std::mem::take(&mut o.textures_delta.set); let frees=std::mem::take(&mut o.textures_delta.free); renderer.apply_parts(sets,frees); }",
            "fn clear_nontexture(input: &mut Vec<u8>) { input.clear(); }",
            "#[test] fn transfer_parts() { let mut o=ctx.end_pass(); let sets=std::mem::take(&mut o.textures_delta.set); let frees=std::mem::take(&mut o.textures_delta.free); renderer.apply_parts(sets,frees); }",
            "#[test] fn direct_parts() { let mut o=ctx.end_pass(); renderer.apply_parts(std::mem::take(&mut o.textures_delta.set),std::mem::take(&mut o.textures_delta.free)); }",
            "fn conditional(delta: &mut TexturesDelta) { if delta.is_empty() { delta.clear(); } }",
                        "impl Damage { pub(super) fn retire(&mut self, delta: &mut TexturesDelta) -> bool { let keep = delta.is_empty(); delta.clear(); self.reset(); keep } }",
            "#[test] fn transfer() { let mut o=ctx.end_pass(); renderer.upload(std::mem::take(&mut o.textures_delta)); assert!(ready); }",
        ]:
            with self.subTest(src=src):
                self.assertEqual(codes(src), [])


    def test_m32xd_exact_synthetic_delta_replay(self):
        for label, src, expected in (
            ("set", "#[test] fn damage(){ let mut d=egui::TexturesDelta::default(); d.push(id, image()); assert!(damage.prepare(&d)); d.set.clear(); }", ["synthetic-delta-escape", "synthetic-delta-clear"]),
            ("frees", "#[test] fn bounded(){ let mut frees=TexturesDelta::default(); frees.free(id); let seen=comparable(&frees); frees.clear(); assert!(seen);}", ["synthetic-delta-clear"]),
            ("detached", "#[test] fn damage(){ let mut d=TexturesDelta::default(); d.free(id);if skip {return;} send(d);}", ["synthetic-delta-escape"]),
            ("wrapped", "#[test] fn damage(){let mut out=egui::FullOutput::default();out.textures_delta.push(id, input);assert!(damage.prepare(&out.textures_delta));out.textures_delta.set.clear();}", ["bare-clear", "synthetic-delta-escape"]),
            ("safe", "#[test] fn damage(){let mut tex=crate::test_textures::FrameTextures::default();let mut out=egui::FullOutput::default();out.textures_delta.push(id,input);tex.with_frame(&mut out,|cache,raw|{assert!(damage.prepare(&raw.textures_delta));});}", []),
            ("close", "#[test] fn retire(){let mut d=TexturesDelta::default();d.free(id);assert!(!damage.discard_unsubmitted_close(&mut d));assert!(d.is_empty());}", []),
            ("empty", "#[test] fn sample(){let clean=TexturesDelta::default();assert!(comparable(&clean));}", []),
            ("real", "#[test] fn atlas(){let mut d=TexturesDelta::default();d.push(id,image);assert!(TexturePixels::from_delta(&mut d).is_err());}", []),
        ):
            with self.subTest(label=label):
                self.assertEqual(codes(src), expected)

    def test_m32xd_synthetic_delta_branch_scope_and_ownership(self):
        for body, expected in (
            ("let mut d: egui::TexturesDelta = Default::default();"
             "d.free(id); if done { return; } send(d);", ["synthetic-delta-escape"]),
            ("let mut d = TexturesDelta::default();"
             "d.free(id); if ready { upload(&mut d); } else if skip { return; } "
             "else { upload(&mut d); }", ["synthetic-delta-escape"]),
            ("let mut d = TexturesDelta::default();"
             "if make { d.free(id); assert!(inspect(&d)); d.clear(); }",
             ["synthetic-delta-escape", "synthetic-delta-clear"]),
            ("let mut d = egui::TexturesDelta::default();"
             "d.free(id); { let mut d = Fake::default(); d.clear(); } d.clear();",
             ["synthetic-delta-clear"]),
            ("let mut d = TexturesDelta::default();"
             "d.free.push(id); let read = &d; assert!(inspect(read)); d.clear();",
             ["synthetic-delta-escape", "synthetic-delta-clear"]),
            ("let mut d = TexturesDelta::default();"
             "d.push(id, image); d.free(id); d.set.clear(); assert!(inspect(&d)); d.free.clear();",
             ["synthetic-delta-clear", "synthetic-delta-escape", "synthetic-delta-clear"]),
            ("let mut out = egui::FullOutput::default(); out.textures_delta.free(id);"
             "assert!((ready && renderer.ingest(&mut out)));", ["synthetic-delta-escape"]),
            ("let mut d = TexturesDelta::default();"
             "d.free(id); return forward(d);", []),
            ("let mut d = TexturesDelta::default();"
             "d.free(id); if ready { upload(&mut d); } else { upload(&mut d); } assert!(ready);", []),
            ("let mut d = TexturesDelta::default();"
             "d.free(id); let alias = &mut d; decode(alias); assert!(d.is_empty());", []),
            ("let mut d = TexturesDelta::default();"
             "d.free(id); let f = || { assert!(ready); }; renderer.submit(d);", []),
            ("let mut d = TexturesDelta::default(); d.free(id); if d.is_empty() { d.clear(); } upload(&mut d);", []),
            ("let mut d = TexturesDelta::default(); d.free.reserve(32); assert!(inspect(&d)); d.clear();", []),
        ):
            with self.subTest(body=body):
                self.assertEqual(codes("#[test] fn f() {" + body + "}"), expected)

    def test_m32xd_synthetic_real_unwind_guard_not_deferred_alias(self):
        # Actual guard structures in test_textures.rs: the invalid delta
        # origin and assertion remain observable after cleanup on unwind.
        source = ("use std::panic::{AssertUnwindSafe, catch_unwind}; "
                  "#[test] fn fixture() { let mut out = FullOutput::default();"
                  "out.textures_delta.push(id,image);"
                  "let error = catch_unwind(AssertUnwindSafe(|| {"
                  "cache.with_frame(&mut out, |_, _| panic!(\"actual failure\"));"
                  "})).expect_err(\"must fail\"); assert!(out.textures_delta.is_empty()); }")
        self.assertEqual(codes(source), [])
        self.assertEqual(codes(source.replace("cache.with_frame", "let mut out = out; cache.with_frame")), [])
        self.assertEqual(codes(source.replace(
            "let error = catch_unwind(AssertUnwindSafe(|| {",
            "let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {",
        )), [])
        self.assertIn("synthetic-delta-escape", codes(source.replace(
            "use std::panic::{AssertUnwindSafe, catch_unwind};", "use custom::{AssertUnwindSafe, catch_unwind};",
        )))
        self.assertIn("synthetic-delta-escape", codes(source.replace(
            "cache.with_frame", "assert!(wrong_order); cache.with_frame",
        )))
        literal = ("#[test] fn example() { let mut out = egui::FullOutput { ..Default::default() };"
                   "out.textures_delta.free(id); if skip { return; } renderer.submit(out); }")
        self.assertEqual(codes(literal), ["synthetic-delta-escape"])

    def test_m32xd_synthetic_delta_distinguishes_type_and_test_scope(self):
        for src in (
            "struct TexturesDelta; #[test] fn same() { let mut d = TexturesDelta::default();"
            "d.free(id); assert!(ok); d.clear(); }",
            "use other::{Nested, TexturesDelta}; #[test] fn same() { let mut d = TexturesDelta::default();"
            "d.free(id); assert!(ok); d.clear(); }",
            "use other::Fake as TexturesDelta; #[test] fn same() {"
            "let mut d = TexturesDelta::default(); d.free(id); assert!(ok); d.clear(); }",
            "#[test] fn qualified() { let mut d = other::TexturesDelta::default();"
            "d.free(id); assert!(ok); d.clear(); }",
            "fn production() { let mut d = egui::TexturesDelta::default();"
            "d.free(id); assert!(ok); d.clear(); }",
            "mod egui { pub struct TexturesDelta; } #[test] fn local_module() {"
            "let mut d = egui::TexturesDelta::default(); d.free(id); assert!(ok); d.clear(); }",
        ):
            with self.subTest(src=src):
                self.assertEqual(codes(src), [])
        src = ("use other::TexturesDelta; #[test] fn real() {"
               "let mut d = egui::TexturesDelta::default(); d.free(id); d.clear(); }")
        self.assertEqual(codes(src), ["synthetic-delta-clear"])
        src = ("#[cfg(test)] mod tests { use egui::{TexturesDelta, Color32}; fn helper() {"
               "let mut d = TexturesDelta::default(); d.free(id); d.clear(); } }")
        self.assertEqual(codes(src), ["synthetic-delta-clear"])

    def test_m29ry_cli_base_delta_and_fingerprint_stability(self):
        old = (
            "fn base_case() {\n"
            "    let mut out = ctx.run_ui(input, paint);\n"
            "    assert!(!out.shapes.is_empty());\n"
            "    crate::test_textures::finish_frame(&ctx, &mut out);\n"
            "    ctx.end_pass();\n"
            "}\n"
        )
        with tempfile.TemporaryDirectory(prefix="m29ry-delta-") as tmp:
            root = Path(tmp)
            f = root / FILE
            f.parent.mkdir(parents=True)
            f.write_text(old, encoding="utf-8")
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(root), *args], env=env).decode().strip()
            git("init", "-q")
            git("add", FILE)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "base")
            args = ["--root", str(root), "--base", git("rev-parse", "HEAD"), "--changed-only"]
            # Line shift + comment only -> 0 new violations
            f.write_text("// shifted\n" + old, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(args), 0)
            self.assertIn("0 new violations", out.getvalue())
            # Add a new unwrap assignment + second assert before finish -> 2 new violations
            f.write_text(
                old.replace(
                    "    assert!(!out.shapes.is_empty());\n",
                    "    let x = maybe.unwrap();\n"
                    "    assert!(!out.shapes.is_empty());\n"
                    "    assert!(!out.shapes.is_empty());\n",
                ),
                encoding="utf-8",
            )
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(args), 1)
            text = out.getvalue()
            self.assertIn("2 new violations", text)
            self.assertIn("panic-before-finish", text)
            # Reordering finish_frame before assert -> 0 new violations
            f.write_text(
                old.replace(
                    "    assert!(!out.shapes.is_empty());\n"
                    "    crate::test_textures::finish_frame(&ctx, &mut out);\n",
                    "    crate::test_textures::finish_frame(&ctx, &mut out);\n"
                    "    assert!(!out.shapes.is_empty());\n",
                ),
                encoding="utf-8",
            )
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(args), 0)
            self.assertIn("0 new violations", out.getvalue())
            # Full scan still reports original discarded-call debt.
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(lint.main(["--root", str(root)]), 1)
            self.assertIn("discarded-call", out.getvalue())


if __name__ == "__main__":
    unittest.main(verbosity=2)
