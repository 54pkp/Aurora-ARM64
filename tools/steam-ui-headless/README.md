# TB-1.5 Windowless Steam UI smoke

The standalone CLI renders the live Steam `steam_ui` header and footer layout,
chrome and vector glyph painters from fixed synthetic state. `home-chrome`
captures both bars on one neutral 1920×1080 canvas. `home-header` and
`home-footer` isolate their bands without changing coordinates. The original
`home-footer-wash` scene remains the default for the legacy one-argument form.
Additional fixed state captures are available: `home-search` (expanded search),
`home-status` (download/recording/notification/charging status, no actual actions),
`home-lower-tabs` (scrolled header and shoulder hints), `library-chrome`,
`detail-chrome`, and `settings-chrome`. Home fixtures use the same search-area
adjustment and contextual action icons as the desktop painter. All use the
shared header/footer implementation, not a separate layout replica.
`home-recents` and `home-recents-tail` add the production Home carousel geometry,
separator, unfetched-title and fallback capsule painters, and Library tail on
synthetic labels, at start and end of the scroll range. They do not emulate
focus/animation or the Home news/art model.

Every scene is render-only: no app, window, input, account, settings, network
or native-action backend exists; power, exit and sleep are ignored.

Run only with the approved shared target idle, from an MSVC toolchain shell:

```powershell
$env:CARGO_TARGET_DIR = 'D:\Aurora-ARM64\target\win-ui-harness'
$env:AURORA_HEADLESS_RENDER_ONLY = '1'
cargo test --offline --locked --target x86_64-pc-windows-msvc --manifest-path tools/steam-ui-headless/Cargo.toml
cargo run --offline --locked --target x86_64-pc-windows-msvc --manifest-path tools/steam-ui-headless/Cargo.toml -- home-chrome .\home-chrome.png
```

Each capture requires a fresh output file. The fixture uses checked-in
Inter/Phosphor fonts (including numeric fallback when no bundled monospace face is present), a monogram, a fixed clock and synthetic status; it reads
no user assets. The CPU rasterizer handles clipped meshes and the single
managed egui font atlas at 1 pixel per point; callbacks and external textures
are rejected. It paints only a synthetic no-art recents strip rather than the complete Home body, does not reproduce Linux CJK/font hinting or GPU blending, and neither captures a running Aurora instance nor scores official pixels.
