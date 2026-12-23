# TB-1.5 Windowless Steam UI smoke

The standalone CLI uses the live non-Odin SteamOS Home footer wash painter, runs one
egui frame with no input, tessellates its clipped meshes, and saves an opaque
1920x1080 PNG. It never constructs the Aurora app, initializes a window,
reads account/settings data, or attaches an input or native-action backend.
Power, exit and sleep callbacks are explicitly ignored. Run from the approved
worktree in a Windows Rust toolchain shell:

\`\`\`powershell
$env:CARGO_TARGET_DIR = 'D:\Aurora-ARM64\target\win-ui-harness'
$env:AURORA_HEADLESS_RENDER_ONLY = '1'
cargo test --offline --locked --manifest-path tools/steam-ui-headless/Cargo.toml
cargo run --offline --locked --manifest-path tools/steam-ui-headless/Cargo.toml -- .\home-footer-wash.png
\`\`\`

Only run with the shared target idle; do not create a slot-local Cargo target.
The CLI requires a new output file and exactly the render-only opt-in above.
The smoke renderer handles clipped, untextured, premultiplied color triangles
at 1 pixel per point; it rejects textured draws and custom paint callbacks.
It is not a full Home capture, does not model LCD fonts, art or GPU blending
differences, and does not compare to a golden image. Next: capture the live
full-footer scene with a read-only synthetic frame, add texture-atlas support,
and establish a reproducible reference diff separately.
