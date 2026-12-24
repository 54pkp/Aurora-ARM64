# TB-1.5 Windowless Steam UI smoke

This standalone renderer has no application/session, native input, network, window,
or platform-action backend. Power, exit, and sleep stay no-ops. Every command
requires exactly `AURORA_HEADLESS_RENDER_ONLY=1`.

The original 12 scene names and legacy one-argument footer-wash capture remain.
`home-recents-cjk` adds an isolated Han-font smoke; `home-recents-textured` adds
artwork through the CPU rasterizer. `--list-scenes` lists the stable names and
`--all NEW_DIRECTORY` writes one fresh 1920x1080 PNG per scene. It never
overwrites an image, and refuses an existing batch directory.

For measured Home, the BigArt mask/crop, standard Header-derived CSS glow,
and news art cover use the production Home painters. The harness supplies
the recorded viewport and manifested assets, not account data or golden PNG
pixels. The desktop uses the same painters with current-focus Hero/Header and
live news images; it does not import a historical seasonal Store banner.
Home chrome shares the translucent material and Deck badges. Only the
windowless compositor can supply a same-frame pixel surface to the shared
footer blur today; in the desktop renderer the bar retains its translucent
scrim rather than substituting a fake backdrop.

The headers/footers, Home recents/real Hero projection, Library background,
category tabs and shelf, Detail Hero/action band and lower tabs, and the
home-main-menu row faces share
the production paint source. The windowless adapter supplies static visual
state and only checked-in or manifested textures. It never creates a live
BigPicture, requests URLs, or dispatches menu actions.

Without external fixtures the content is synthetic. With fixtures, Home uses
the real staged covers, avatar and Simplified Chinese translations from Aurora's
i18n catalog. The isolated fixture viewport uses the Home, Library and Detail
1080p layout samples (1353 x 761 rounded CSS px at DPR 1.42). The 41.5 CSS px
footer uses 12 CSS px bold and the verified SC face of the staged bold Noto
collection when present. The Home reference state has controller prompts;
Library, Detail and Settings have keyboard prompts (Shift+Tab, Enter and Esc,
plus the Library actions). Those use the observed 24 CSS px keycaps and
localized 22 CSS px line boxes. Non-fixture scenes retain their smoke layout;
no production hit targets or input paths are changed. egui's logical
coordinates become output pixels once, including the mesh clips.
For a measured fixture run, set `AURORA_HEADLESS_CAPTURE_LAYOUT_DIR` to the
authorized reference layout directory (also works via `run-headless-render.ps1`).
It validates the zh-CN Home, Library, Detail and Settings sidecars, rejects
disagreement on either axis or DPR, and never loads pixels or textures from
those files. The measured Settings Internet scene draws its navigation rail,
localized static headings, explicit name-hidden network rows and the captured
Wi-Fi switch silhouette from allowlisted DOM bounds. Navigation and content use a fresh TC-3 CSS flow from the viewport and intrinsic
measurements, not absolute reference node positions. Only fields with the observed two
trailing peer-shape geometry get the name-hidden network label; generic button
surfaces are not classified as networks. No indicator semantics are inferred.
The switch status is labeled unverified: measured thumb position is not a
radio-state observation. With no separate state document, the switch/connection
and peer states remain unknown (no directional thumb or inferred marker).
The optional AURORA_HEADLESS_SETTINGS_STATE_FILE selects a strict anonymous
observation document independently of the layout bytes. Scene, locale,
viewport, endpoint geometry and anonymous group counts must agree; formatting
or ordering of equivalent JSON does not change appearance. The supplied
recorded observation contains only independently verified control ink and
anonymous silhouette roles, never names, credentials, security/strength or
live radio state. The renderer uses canonical palette tokens, not gold pixels. It ignores
capture text and images, has no live network provider or input handler, and
leaves SSIDs, signal/security and connection values unpainted.
The measured Settings transparent header inherits the two full-height TC-3
pane materials instead of painting an opaque extra page title.
It also withholds the generic smoke radio/clock/
battery/account-presence values; status cells remain reserved, and independently
manifested avatar art is not treated as presence evidence.
A different or incomplete Internet layout fails closed. --fixture-dir combined
with settings-chrome or --all requires the layout-directory opt-in: missing
evidence is an error before any output directory or PNG is created. This
prevents an empty Settings body from being included in a measured comparison.
Standalone fixture scenes other than Settings may still use the legacy Odin
profile; no-fixture Settings remains a chrome-only smoke, not a measured
candidate.
The footer uses the production controller glyphs and the captured keyboard
box sizes; labels use the zh-CN catalog, not a screenshot or baked text.

The body scenes are still partial. The localized tab labels are fixture
visual state only: the sanitized assets do not prove full-library counts,
per-game dates, or Detail activity/metadata. Those remain unpainted. Modal
transitions and backdrop blur are not simulated by this adapter. The CPU renderer
does not emulate device hinting, GPU blending, input, animation or real accounts.
Without scene bindings, the six legacy fixture covers and first-game Detail art
do not guarantee matched games in the reference. No missing art may be read from
golden screenshots or hidden with masks.

## Optional Display parent color-entry ROI (not a complete page)

The five requested Settings child routes account/interface/voice/store and
/colorsettings have no official same-state gold layout in the TC-3 route tree.
The Display parent default capture does prove the public Adjust Display Colors
secondary button and its owning field. This narrow scene is explicit only:
settings-display-color-entry is excluded from --all and never emits a synthetic
or missing-state placeholder. It uses the TC-3 column/row flow, observed
intrinsic field sizes, zh-CN catalog caption and a separate strict anonymous
observation document. The Secondary caption uses its measured 16/20 CSS
regular line, field ink and native CJK face baseline; only this isolated
entry scene uses unboosted grayscale glyph coverage. Schema v2 records a
relative caption baseline in the 20 CSS px line box (15.125 CSS px for the
observed public label). It was independently measured from both ink edges
and the manifest Noto SC Regular outline at captured DPI; no screenshot
pixels or absolute caption positions are consumed by the painter.
Its layout width uses
the measured full-pane CSS extent (the raster is still clipped once). It does not capture hardware values, grant input, prove
navigation to /colorsettings, or represent the rest of Display's body.

To render this entry only, set AURORA_HEADLESS_CAPTURE_LAYOUT_DIR to the
approved golden directory and AURORA_HEADLESS_DISPLAY_COLOR_STATE_FILE to
tools/steam-ui-headless/fixtures/settings.display.color-entry.recorded.display-entry-state.json
in the current checkout. Invoke settings-display-color-entry OUTPUT.png
--fixture-dir DIR. Compare only the evidenced parent entry ROI; a whole-page
MAE would not signify a completed Display or /colorsettings page.
The frozen Internet fixture and its --all scene set are unchanged.

## Approved local Windows fixture

From a configured MSVC shell with the approved shared target available:

```powershell
$env:CARGO_TARGET_DIR = 'D:\Aurora-ARM64\target\win-ui-harness'
$env:AURORA_HEADLESS_RENDER_ONLY = '1'
$env:AURORA_HEADLESS_CAPTURE_LAYOUT_DIR = 'D:\Aurora-Tools\steamos-golden-1080p'
$env:AURORA_HEADLESS_SETTINGS_STATE_FILE = Join-Path (Get-Location) 'tools\steam-ui-headless\fixtures\settings.internet.recorded.settings-state.json'
$manifest = 'tools/steam-ui-headless/Cargo.toml'
cargo test --offline --locked --target x86_64-pc-windows-msvc --manifest-path $manifest
cargo run --offline --locked --target x86_64-pc-windows-msvc --manifest-path $manifest -- --all "$env:CARGO_TARGET_DIR\qa-local-run-new" --fixture-dir 'D:\Aurora-Tools\win-ui-fixture'
```

For one frame use `home-recents-textured OUTPUT.png --fixture-dir DIR` instead
of `--all`. The input is the owner-authorized, sanitized, manifest-only local
snapshot. If its manifest names a \`golden_scene_bindings\` file, the bounded
locale/schema and AppID lists are validated before loading art. Home uses the
bound carousel, focused header and Hero; Library uses the ordered first two
bound rows; Detail selects its own Hero/logo independent of Home. Bindings
never resolve golden screenshots as textures. Without bindings the earlier
six-game artwork smoke is retained. Art, avatar and font must match their
manifest size and SHA-256 before use. These fixture bodies cover specific
layout bounds, not all labels, artwork slots, bylines or real focus behavior.
The dsh44 zh-CN TUNIC Detail binding uses the production Play, action-icon,
and Activity rail painters with its captured default state. Other bound games
retain their artwork-only Detail projection. Optionally stage that Detail
game's separately captured hero_blur (or hero_blur_zh) as digest-checked game_art
under its own assets/librarycache/<appid>/ directory. Never redirect this slot
to a sharp Hero or reference PNG; the staged fixture without that slot retains
its glass material. Same-view playtime, compatibility, friends and activity
data remain absent.

Home dsh44 zh-CN first-focus order is 70300, 553420, 3405340, 4842880,
210970, 460950, 736260 (focus/Hero 70300). That exact legacy six-ID binding
(without 4842880) resolves to the same seven captured positions without
editing the shared fixture or reference. Only a declared, verified AppID
4842880 300x450 capsule paints the fourth position. Unstaged art leaves
it blank and does not shift the following cards; declared but invalid art
fails closed. Other six-game bindings keep their own packed order.
Fixture startup records missing 4842880 capsule, selected 920x430 header_2x,
and the bound Detail hero_blur separately. The ordinary same-AppID header can
still display when 2x is absent; it is not a replacement for the Home Hero
or a claim that the captured asset exists.
The exact bound Installed/Recent Library grid matches public capture labels
including SteamOS Compatible (not Great On Deck), Favorites and Collections
with their actual zh-CN LibraryTab_* wording. It reserves the category count
positions, selected tab, F6/F7 flanks, Recent heading and its observed 1 CSS px
fading Rule, date
strips and focused badge shell. The observed right badge is SteamOS Compatible
(21x21, #199fff), not an Installed or Deck Verified badge. The source-backed
blue vector keeps its check transparent. The left white glyph matches the
public generic FullController SVG, not a specific active device. Both use
the source contour negative spaces. Actual category totals and play dates remain
absent if not staged; the 12 visible cards are never treated
as an installed total. The existing staging inventory installed_total is not a capture count. An optional sanitized, SHA256-verified manifest entry
`library_grid_state` of kind `library_grid_state` may provide schema_version 1,
sanitized=true, locale zh-CN, tab installed, sort recent, the exact grid_appids,
focused_appid 553420, seven optional counts with explicit count_categories
["steam_os_compatible", "all_games", "installed", "favorites", "collections",
"non_steam", "soundtracks"] in that order, twelve optional typed recent_dates
(today/yesterday/calendar). The optional focused_badges array must be
["controller_full", "steam_os_compatible"] or omit either value (the
observed badges are retained); other types/order are rejected.
Mismatched
or unknown state fails closed. No live account history, free-form private
labels or capture file contents are read by the renderer.
Badge provenance: captured DOM nodes 62-64 of library.grid.default.layout.json;
local static SteamUI sp.js modules 41558 (GT/T), 42095 (ZjT), 66363 (controller
support), 83420 feature I._j (FullController), 69385 ControllerStatus, and
css/sp.css SteamOSCompatCompatible. Isolated controller glyph IoU at DPR 1.42,
same 4x4 coverage for every candidate: generic full .8225, none .6223,
partial .4136, PS4 full .5828, PS5 full .5749; full wins by .2002.
Controller full public SVG path SHA256: 2623d308a230ce7c6dfb9d759126d6800299bd8138ae018242be2ccfb894f6f0. Public static source SHA256:
sp.js 692083495994d2b2cf686effd89c11fa987aefa45787cbfa212627c37eda9c7a;
sp.css d573d9d1db6c233e30b6e6378b6c4d211c9ae318cc418c7fc20a0fe40fec99af.
Category labels verified against capture DOM 27/30/33/36/39/42/45 and public
steamui_schinese-json.js SHA256
7c60ca78cfebffbe4da92d24d6f971ab917c6b29b597dba4d6336be2e471728a.
Recent Rule from AppGridSectionHeader/Rule static CSS and visible reference
rows 171-172; no capture counts or account-specific dates imported.
The loader bounds decode size, rejects off-root paths and unknown textures, and
uses the SC face of the staged NotoSansCJK-Regular collection (index 2); a
manifested DroidSansFallbackFull TTF is supported when that TTC is absent. A
missing asset, malformed file or missing Han coverage fails rather than
silently substituting art. Without a fixture directory, the CJK scene uses the
small already-checked-in independently licensed Droid subset; see its
[license and provenance](../../apps/desktop/src/bigpicture/steam_ui/sort_font_w52/SOURCE.md).
Do not copy or commit staged artwork, avatars, external fonts, rendered QA PNGs,
or golden references. The alternative `--texture PNG_OR_JPEG` accepts one local
synthetic or licensed PNG/JPEG on the textured scene, without the real-fixture manifest.

## Produce an unmasked QA triptych

After capturing, use the existing script as-is. Supply an independently scoped,
same-resolution reference; never use a golden screenshot as a texture input.
Omit `--masks` so artwork and avatars are counted. The helper exits 1 on threshold
miss while still writing the triptych. That means this capture is **not** ready
for a parity sign-off; a missing corresponding reference is also not a pass.

```powershell
$golden = 'D:\Aurora-Tools\steamos-golden-1080p'
$run = "$env:CARGO_TARGET_DIR\qa-local-run-new"
python -B 'D:\Aurora-Tools\odin3-ui-shell-diff.py' --ref "$golden\home.topbar.default.png" --cand "$run\home-recents-textured.png" --threshold 1.5 --heatmap-out "$run\home-triptych.png"
```

Repeat for the matched Library and Detail references if evaluating those
smoke states. Scores diagnose differences; they do not establish device
rendering fidelity or completion of unsupported scenes.

### Detail footer A/B probe

The hero veil, same-game reflection/body tint, and retained Detail footer
material use production-owned code also used by the live Steam skin. The
frame-backed diagnostic uses the shared footer painter's alternate material;
live Glow currently has no verified pre-footer frame adapter, so desktop
retains its normal material rather than substituting a screenshot or hero
texture for the composited lower scene.

The retained measured TUNIC Detail default still uses the best candidate and
reports missing independent Activity state. To evaluate actual scene readback
without replacing that default, append `--detail-footer-probe` as the **last**
argument of the measured `detail-chrome OUTPUT.png --fixture-dir DIR` invocation
above, using a fresh output file and the same fixture/layout digests. All four
measured layout sidecars, the bound installed TUNIC Activity, and its separate
same-game blur are required. The probe is not admitted to `--all`, other scenes
or synthetic smoke. No environment setting changes the default.

The opt-in uses the actual composed pre-footer candidate (not gold pixels and
not a sampled/fitted color): three separable box passes per axis approximate
CSS `blur(100px)` at the measured DPR, a black .50 overlay, an independent 1 CSS
pixel 0/.05/.05/0 border, then the undimmed localized legend. Its missing
lower Activity data makes the result diagnostic only, not compositor parity.
Omit the switch for immediate rollback. Keep the before/after raw frames
and zero-mask metrics; do not promote this probe on threshold alone. This
path cannot attest to native scroll, owner routing, Gear/QAM/menu/OSK/modal
stacking or device acceptance.


## TB-1.5 archive ordinals 08–14: Library projection diagnostics

The separate, opt-in CLI is:

    --tb15-library-batch NEW_DIRECTORY --fixture-dir DIR --evidence JSON

Use the original W52CI I2 scene-bindings-and-diff.json and its pinned,
sanitized fixture directory. The slice is not part of --all. Run offline
with AURORA_HEADLESS_RENDER_ONLY=1, the existing shared Windows target,
a fresh LaneId directory, and the normal Global\AuroraWinUiHarnessBuildLock
mutex. Do not run retention cleanup against other lanes' evidence.

The four projections use the shared Library backplate, rail and resting
portrait painters. Only exact owner/slot capsule or capsule_zh bytes are
read and checked, and missing cards do not shift order. The legacy
GreatOnDeck route in this archive visibly says SteamOS Compatible.
Downloads, Collections, and Non-Steam have held output (no placeholder PNG).
The report never certifies focus, account status, counts, independent
same-state equivalence, pixel or device passes. The four PNGs intentionally
omit dynamic chrome, focus and other unbound state. They are diagnostics,
not candidates for the W52CI independent-witness gate.
