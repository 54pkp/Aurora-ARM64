# Contributing to Aurora

Thanks for helping! A few things keep the project easy to work on.

## Pull requests

- **Title = changelog line.** Start it with a type, then say what changes for
  the user:
  - `feat: show player counts on game pages` (new feature, next minor version)
  - `fix: friends list no longer jumps when someone comes online`
  - `perf:`, `ui:`, `i18n:` (translations), `docs:`, `chore:`, `ci:`, `refactor:`, `test:`
  - Add `!` for breaking changes: `feat!: …`
- PRs are **squash-merged**, so the title is what ends up in the history.
- CI must pass: it builds on Windows and runs `cargo test --workspace`.
- Every merge to `main` produces a test build (setup + portable zip) on the
  workflow run's page, so you can try your change before it's released.

## Releases (maintainers)

Merging PRs doesn't publish anything by itself. A bot keeps an open
"chore(main): release X.Y.Z" PR with the version bump and changelog.
Merge it when you want to ship: the release is built and published, and
installed copies of the app update themselves from it.

## Code

- Rust 2024, GNU toolchain (see `rust-toolchain.toml`). `cargo run -- --demo`
  runs the app with sample data, no sign-in needed.
- Every user-visible string goes through `t!("…")`, with a Russian line in
  `crates/i18n/locales/ru.toml`. `cargo test -p i18n` lists missing ones.
- Never add anything that touches games' anti-cheat. Games with VAC, EAC or
  BattlEye always run through the official Steam client.
- Payments stay on Steam's website.

## Translations

Copy `crates/i18n/locales/ru.toml`, translate the right-hand side, and add a
`Lang` variant in `crates/i18n/src/lib.rs`.

## Headless egui test textures

Shape/input-only tests should call `crate::test_textures::finish_frame(&ctx, &mut out)`
after every `run_ui` or `end_pass`, including warm-up and sizing frames.
It consumes real uploads/frees in order and leaves `out.shapes` and other
nontexture output available. The private cache lives for one egui Context;
Context clones share it, independent contexts do not. Use one consumer
throughout a Context's life; do not mix this helper with an explicit cache
for different frames of the same Context.

When several games, pages, or scale factors reuse one Context, keep its
cache across the entire loop. The second page may receive only a partial
font atlas update. Constructing a new cache in each iteration loses the
original atlas even if every individual frame calls `finish`. Exercise the
second page in the regression. Pass the native `egui::Context` or its clone
to existing callbacks. Avoid wrapping it in another context type or
introducing a separate per-fixture mutex and data key.

Tests that inspect texture uploads or sample rendered pixels should keep a
single explicit `FrameTextures::default()` and use
`textures.with_frame(&mut out, |frame, output| { ... })` (sample
`frame.image(id)` after uploads, before frees). Preserve real specialized
samplers, upload assertions, and failure paths. A callback that mutably
captures fixture state or an explicit cache is `FnMut`: bind it as
`let mut draw_frame = ...;` or pass `&mut` to a caller expecting
`FnMut`; do not capture the same `&mut FrameTextures` in multiple
live closures. For shape-only callbacks, `finish_frame` removes that
explicit mutable-cache capture.

Consume every `FullOutput` immediately after `run_ui` or `end_pass`, before
running any `assert*!`, `unwrap`, `expect`, explicit `panic!`/`unreachable!`,
or early exit (`return` / `?`). If a failure unwinds while `FullOutput` still
holds a nonempty `TexturesDelta`, `epaint`'s `Drop` `debug_assert` triggers a
double panic and aborts the test process, masking the original assertion.
Run shape and layout assertions after `finish_frame(&ctx, &mut out)` or
`textures.finish(&mut out)`. When a test needs to inspect raw
`output.textures_delta` entries before consumption, put those assertions inside
`textures.with_frame(&mut out, |frame, output| { ... })` on the same
persistent cache so its drop guard drains the delta even if an assertion
panics.
Before any conditional, early exit or potentially panicking index into
`shapes` or `viewport_output`, hand off the complete delta even when
using a specialized renderer (not just `finish_frame`). A fixture should
not reimplement an uploader by taking/draining both `set` and `free`.
Keep texture lifetime management in the shared guard; sample pixels and
retain real decode/validation within its protected callback or an actual
renderer that takes ownership.

Synthetic commands have the same lifetime rule. Put nonempty test batches in a
`FullOutput::default()` and use the same persistent cache even without `run_ui`:

```rust
let mut out = egui::FullOutput::default();
out.textures_delta.free(id); // previously uploaded to this test cache
textures.with_frame(&mut out, |frame, out| {
    assert!(frame.image(id).is_some());
    assert!(!out.textures_delta.is_empty());
});
assert!(textures.image(id).is_none());
```

Do not replace the guard with `clear`, `set.clear`, or `free.clear`. Read-only
empty deltas, real renderer validation and the explicit closing retirement
path retain their existing behavior.

Read the viewport ID and frame or pass counters before entering a
`Context::data_mut` callback. Accessing the same Context there, including
through `finish_frame`, can deadlock. Avoid indirect reentry as well: compute
keys or metadata from any helper that takes the same `Context` or `Ui` before
entering the write-lock callback. Finish the frame after the callback
returns. When a helper spans multiple frames, pass it the existing cache
by mutable reference. For image regressions, inspect the texture on the
rectangle's brush and check the resulting mesh or pixels after tessellation.

Run `python tools/check_headless_textures.py --root <absolute-source-root> --base <full-ancestor-SHA>`
and targeted regressions against the actual build. Never discard or clear
nonempty deltas, swallow assertions, use user directories, or load private
materials in test fixtures.
