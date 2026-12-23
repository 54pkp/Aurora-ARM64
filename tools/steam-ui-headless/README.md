# TB-1.5 Windowless Steam UI smoke

The standalone CLI renders the live Steam `steam_ui` header and footer layout,
chrome and vector glyph painters from fixed synthetic state. `home-chrome`
captures both bars on one neutral 1920×1080 canvas. `home-header` and
`home-footer` isolate their bands without changing coordinates. The original
`home-footer-wash` scene remains the default for the legacy one-argument form.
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
Inter/Phosphor fonts, a monogram, a fixed clock and synthetic status; it reads
no user assets. The CPU rasterizer handles clipped meshes and the single
managed egui font atlas at 1 pixel per point; callbacks and external textures
are rejected. It does not draw the Home body, reproduce Linux CJK/font hinting
or GPU blending, capture a running Aurora instance, or score official pixels.
