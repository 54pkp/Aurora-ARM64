//! Skin-aware CSS theme and bounded gamepad focus injection bridge for
//! third-party `@decky/ui` (DFL) Decky Loader plugins.

use crate::bigpicture::steam_skin_switch::ActiveSkin;
use crate::bigpicture::steam_skin::SpPalette;
use egui::Color32;
use std::fmt::Write as _;

/// Identifies the inputs used to generate the cached live WebView stylesheet.
pub(super) const VISUAL_PREF_CACHE_KEY: &str = "decky-visual-pref-key";

/// Minimum supported Decky plugin UI scale percentage.
pub const MIN_UI_SCALE_PCT: u8 = 100;
/// Maximum supported Decky plugin UI scale percentage.
pub const MAX_UI_SCALE_PCT: u8 = 150;

/// Active Big Picture skin injected into Decky plugin web views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DeckySkinTheme {
    /// Explicit legacy palette fixture, never emitted by the Game Mode bridge.
    #[cfg(test)]
    AuroraDefault,
    /// Valve Steam Deck Game Mode (`sp.css`) verified neutral-grey palette.
    #[default]
    SteamGameMode,
}

/// Visual and accessibility preferences forwarded to Decky plugin web views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeckyVisualPrefs {
    pub skin: DeckySkinTheme,
    pub reduced_motion: bool,
    pub high_contrast: bool,
    /// UI scale percentage, clamped to `100..=150`.
    pub ui_scale_pct: u8,
}

impl Default for DeckyVisualPrefs {
    fn default() -> Self {
        Self {
            skin: DeckySkinTheme::default(),
            reduced_motion: false,
            high_contrast: false,
            ui_scale_pct: MIN_UI_SCALE_PCT,
        }
    }
}

impl DeckyVisualPrefs {
    /// Constructs visual preferences with `ui_scale_pct` clamped to `100..=150`.
    pub const fn new(
        skin: DeckySkinTheme,
        reduced_motion: bool,
        high_contrast: bool,
        ui_scale_pct: u8,
    ) -> Self {
        Self {
            skin,
            reduced_motion,
            high_contrast,
            ui_scale_pct: clamp_ui_scale_pct(ui_scale_pct),
        }
    }

    /// The Decky drawer is a Game Mode surface, not a second skin selector.
    /// Accept the shell's typed value for existing callers, but do not let a
    /// compatibility token resurrect the legacy palette.
    pub(crate) fn from_active_skin(
        _skin: ActiveSkin,
        reduced_motion: bool,
        high_contrast: bool,
        ui_scale_pct: u8,
    ) -> Self {
        Self::new(DeckySkinTheme::SteamGameMode, reduced_motion, high_contrast, ui_scale_pct)
    }

    /// Secondary WebViews may read before the drawer publishes its first frame
    /// or after a reconnect. Only accessibility comes from the context.
    pub(super) fn from_ctx(ctx: &egui::Context, instant_menus: bool, fallback_scale: u8) -> Self {
        let fallback_motion = crate::bigpicture::paint::is_reduced_motion_ctx(ctx);
        let (motion, contrast, scale) = ctx.data(|d| (
            instant_menus || d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_reduced_motion")).unwrap_or(fallback_motion),
            d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false),
            d.get_temp::<u8>(egui::Id::unique("aurora_decky_live_scale_pct")).unwrap_or(fallback_scale),
        ));
        Self::from_active_skin(ActiveSkin::SteamGameMode, motion, contrast, scale)
    }

    /// A secondary layer can ask for CSS before the drawer repaints on a skin
    /// change. Never serve a stylesheet generated for different preferences.
    pub(super) fn css_for_ctx(self, ctx: &egui::Context, css_key: egui::Id) -> String {
        ctx.data(|d| {
            (d.get_temp::<Self>(egui::Id::unique(VISUAL_PREF_CACHE_KEY)) == Some(self))
                .then(|| d.get_temp::<String>(css_key)).flatten()
        }).unwrap_or_else(|| self.render_css_variables())
    }

    /// Renders the live `--gp*`, `--decky-*`, and `--dfl-*` CSS stylesheet
    /// injected into `<style id="aurora-theme">` inside Decky WebViews.
    pub(crate) fn render_css_variables(&self) -> String {
        generate_decky_theme_css(self)
    }

    /// Returns `ui_scale_pct` clamped to `100..=150`, even if the struct was
    /// constructed via a literal with an out-of-range value.
    pub const fn clamped_ui_scale_pct(&self) -> u8 {
        clamp_ui_scale_pct(self.ui_scale_pct)
    }
}

const fn clamp_ui_scale_pct(pct: u8) -> u8 {
    if pct < MIN_UI_SCALE_PCT {
        MIN_UI_SCALE_PCT
    } else if pct > MAX_UI_SCALE_PCT {
        MAX_UI_SCALE_PCT
    } else {
        pct
    }
}

struct PaletteTokens {
    greyneutral_2: Color32,
    greyneutral_3: Color32,
    greyneutral_6: Color32,
    bg_dark_soft: Color32,
    color_blue: Color32,
    accent_secondary: Color32,
    focus_ring: Color32,
    focus_ink: Color32,
    text_primary: Color32,
    text_muted: Color32,
    border_subtle: Color32,
    surface_hover: Color32,
}

fn hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

impl DeckySkinTheme {
    const fn palette(self) -> PaletteTokens {
        match self {
            // Canonical Steam Deck Game Mode (`sp.css`) tokens sourced from `SpPalette`.
            Self::SteamGameMode => PaletteTokens {
                greyneutral_2: SpPalette::GREYNEUTRAL_2,
                greyneutral_3: SpPalette::GREYNEUTRAL_3,
                greyneutral_6: SpPalette::GREYNEUTRAL_6,
                bg_dark_soft: SpPalette::GREYNEUTRAL_6,
                color_blue: SpPalette::BLUE_8,
                accent_secondary: SpPalette::BLUE_10,
                focus_ring: SpPalette::FOCUS_BG,
                focus_ink: SpPalette::FOCUS_INK,
                text_primary: SpPalette::GREYNEUTRAL_12,
                text_muted: SpPalette::GREYNEUTRAL_11,
                border_subtle: SpPalette::GREYNEUTRAL_8,
                surface_hover: SpPalette::GREYNEUTRAL_7,
            },
            // Historical palette fixture for standalone CSS comparisons only.
            #[cfg(test)]
            Self::AuroraDefault => PaletteTokens {
                greyneutral_2: Color32::from_rgb(0x08, 0x11, 0x12),
                greyneutral_3: Color32::from_rgb(0x0b, 0x17, 0x18),
                greyneutral_6: Color32::from_rgb(0x0f, 0x1e, 0x20),
                bg_dark_soft: Color32::from_rgb(0x17, 0x2d, 0x30),
                color_blue: Color32::from_rgb(0x2d, 0xd4, 0xbf),
                accent_secondary: Color32::from_rgb(0x38, 0xbd, 0xf8),
                focus_ring: Color32::from_rgb(0x2d, 0xd4, 0xbf),
                focus_ink: Color32::from_rgb(0x04, 0x20, 0x1c),
                text_primary: Color32::from_rgb(0xed, 0xf2, 0xf7),
                text_muted: Color32::from_rgb(0x93, 0xaf, 0xae),
                border_subtle: Color32::from_rgb(0x1b, 0x33, 0x36),
                surface_hover: Color32::from_rgb(0x15, 0x29, 0x2b),
            },
        }
    }
}

/// Generates a self-contained CSS stylesheet binding `@decky/ui` (DFL) custom
/// properties, skin palette tokens, UI scaling, gamepad focus rings, and
/// optional reduced-motion / high-contrast accessibility overrides.
pub fn generate_decky_theme_css(prefs: &DeckyVisualPrefs) -> String {
    let palette = prefs.skin.palette();
    let skin_token = match prefs.skin {
        #[cfg(test)]
        DeckySkinTheme::AuroraDefault => "aurora-default",
        DeckySkinTheme::SteamGameMode => "steam-game-mode",
    };
    let contrast_token = if prefs.high_contrast { "more" } else { "normal" };
    let scale_pct = prefs.clamped_ui_scale_pct();
    let scale_whole = scale_pct / 100;
    let scale_frac = scale_pct % 100;

    let gn2 = hex(palette.greyneutral_2);
    let gn3 = hex(palette.greyneutral_3);
    let gn6 = hex(palette.greyneutral_6);
    let bg_soft = hex(palette.bg_dark_soft);
    let blue = hex(palette.color_blue);
    let accent_secondary = hex(palette.accent_secondary);
    let focus_ring = if prefs.high_contrast {
        hex(SpPalette::FOCUS_BG)
    } else {
        hex(palette.focus_ring)
    };
    let focus_ink = hex(palette.focus_ink);
    let text_primary = hex(palette.text_primary);
    let text_muted = hex(palette.text_muted);
    let border_color = if prefs.high_contrast {
        hex(SpPalette::FOCUS_BG)
    } else {
        hex(palette.border_subtle)
    };
    let surface_hover = hex(palette.surface_hover);

    let focus_outline_width = if prefs.high_contrast { "4px" } else { "2px" };
    let focus_outline_offset = if prefs.high_contrast { "3px" } else { "2px" };
    let focus_shadow = if prefs.high_contrast {
        "0 0 0 2px var(--gpFocus-Ink), 0 0 0 6px #ffffff"
    } else {
        "0 0 0 1px var(--gpFocus-Ink), 0 0 0 3px var(--gpFocus-Ring)"
    };
    let scroll_behavior = if prefs.reduced_motion {
        "auto"
    } else {
        "smooth"
    };

    let mut css = String::with_capacity(2560);

    // Core @decky/ui (DFL) + Steam Gamepad UI custom properties (`--gp*`, `--decky-*`, `--dfl-*`).
    let _ = writeln!(
        css,
        ":root {{\n\
         \x20\x20--color-greyneutral-2: {gn2};\n\
         \x20\x20--color-greyneutral-3: {gn3};\n\
         \x20\x20--color-greyneutral-6: {gn6};\n\
         \x20\x20--gpBackground-DarkHard: {gn2};\n\
         \x20\x20--gpBackground-DarkMedium: {gn3};\n\
         \x20\x20--gpBackground-DarkSoft: {bg_soft};\n\
         \x20\x20--gpSystemDarkestGrey: {gn2};\n\
         \x20\x20--gpSystemDarkerGrey: {gn3};\n\
         \x20\x20--gpSystemDarkGrey: {gn6};\n\
         \x20\x20--gpSystemLightestGrey: {text_primary};\n\
         \x20\x20--gpSystemLightGrey: {text_muted};\n\
         \x20\x20--gpColor-Blue: {blue};\n\
         \x20\x20--gpColor-BlueHi: {accent_secondary};\n\
         \x20\x20--gpFocus-Ring: {focus_ring};\n\
         \x20\x20--gpFocus-Ink: {focus_ink};\n\
         \x20\x20--gpFocus-Outline-Width: {focus_outline_width};\n\
         \x20\x20--gpFocus-Outline-Offset: {focus_outline_offset};\n\
         \x20\x20--decky-bg: {gn2};\n\
         \x20\x20--decky-surface: {gn3};\n\
         \x20\x20--decky-surface-elevated: {gn6};\n\
         \x20\x20--decky-surface-hover: {surface_hover};\n\
         \x20\x20--decky-accent: {blue};\n\
         \x20\x20--decky-accent-hi: {accent_secondary};\n\
         \x20\x20--decky-text: {text_primary};\n\
         \x20\x20--decky-text-muted: {text_muted};\n\
         \x20\x20--decky-border: {border_color};\n\
         \x20\x20--decky-focus-ring: {focus_ring};\n\
         \x20\x20--decky-focus-ink: {focus_ink};\n\
         \x20\x20--dfl-bg: {gn2};\n\
         \x20\x20--dfl-surface: {gn6};\n\
         \x20\x20--dfl-accent: {blue};\n\
         \x20\x20--dfl-text: {text_primary};\n\
         \x20\x20--dfl-text-muted: {text_muted};\n\
         \x20\x20--dfl-border: {border_color};\n\
         \x20\x20--dfl-focus-ring: {focus_ring};\n\
         \x20\x20--dfl-focus-ink: {focus_ink};\n\
         \x20\x20--dfl-surface-hover: var(--decky-surface-hover);\n\
         \x20\x20--dfl-accent-hi: var(--decky-accent-hi);\n\
         \x20\x20--dfl-focus-outline-width: var(--gpFocus-Outline-Width);\n\
         \x20\x20--dfl-focus-outline-offset: var(--gpFocus-Outline-Offset);\n\
         \x20\x20--decky-ui-scale: var(--aurora-ui-scale);\n\
         \x20\x20--dfl-active-skin: var(--decky-active-skin);\n\
         \x20\x20--dfl-contrast: var(--decky-contrast);\n\
         \x20\x20--aurora-surface-hover: {surface_hover};\n\
         \x20\x20--aurora-border-subtle: {border_color};\n\
         \x20\x20--decky-active-skin: {skin_token};\n\
         \x20\x20--decky-contrast: {contrast_token};\n\
         \x20\x20--dfl-ui-scale: var(--aurora-ui-scale);\n\
         \x20\x20--aurora-ui-scale-pct: {scale_pct}%;\n\
         \x20\x20--aurora-ui-scale: {scale_whole}.{scale_frac:02};\n\
         \x20\x20color-scheme: dark;\n\
         }}",
        gn2 = gn2,
        gn3 = gn3,
        gn6 = gn6,
        bg_soft = bg_soft,
        text_primary = text_primary,
        text_muted = text_muted,
        blue = blue,
        accent_secondary = accent_secondary,
        focus_ring = focus_ring,
        focus_ink = focus_ink,
        focus_outline_width = focus_outline_width,
        focus_outline_offset = focus_outline_offset,
        surface_hover = surface_hover,
        border_color = border_color,
        scale_pct = scale_pct,
        scale_whole = scale_whole,
        scale_frac = scale_frac,
    );

    // Base document styling & UI scale.
    let _ = writeln!(
        css,
        "html {{ font-size: {scale_pct}%; }}\n\
         body {{ font-size: inherit; }}\n\
         html, body {{\n\
         \x20\x20background-color: var(--color-greyneutral-2);\n\
         \x20\x20color: var(--gpSystemLightestGrey);\n\
         \x20\x20scroll-behavior: {scroll_behavior};\n\
         \x20\x20margin: 0;\n\
         }}",
        scale_pct = scale_pct,
        scroll_behavior = scroll_behavior,
    );

    // An outline paints outside its node. Scroll margins alone cannot reveal
    // the last row beyond the document end. Reserve real, non-compounding
    // space based on the current stylesheet (including accessibility scale).
    css.push_str("html { scroll-padding-block: 1rem; }\n");
    css.push_str("body { box-sizing: border-box; padding-inline: calc(var(--gpFocus-Outline-Width) + var(--gpFocus-Outline-Offset)); padding-block-start: calc(var(--gpFocus-Outline-Width) + var(--gpFocus-Outline-Offset)); padding-block-end: calc(1rem + var(--gpFocus-Outline-Width) + var(--gpFocus-Outline-Offset)); }\n");

    // Standardized gamepad focus ring and scroll-margin rules for @decky/ui
    // and generic interactive elements across any third-party plugin.
    // Focus changes paint only: a focused control must not stack above sticky navigation.
    let native_focus = ".Focusable:focus:not([data-decky-no-ring]),\n\
        .Focusable:focus-visible:not([data-decky-no-ring]),\n\
        [data-decky-focus]:focus:not([data-decky-no-ring]),\n\
        [data-decky-focus]:focus-visible:not([data-decky-no-ring]),\n\
        button:focus-visible:not([data-decky-no-ring]),\n\
        input:focus-visible:not([data-decky-no-ring]),\n\
        select:focus-visible:not([data-decky-no-ring]),\n\
        [tabindex]:not([tabindex=\"-1\"]):focus-visible:not([data-decky-no-ring])";
    let _ = writeln!(
        css,
        ".Focusable,\n\
         [data-decky-focus],\n\
         button,\n\
         input,\n\
         select,\n\
         [tabindex]:not([tabindex=\"-1\"]) {{\n\
         \x20\x20scroll-margin-block: 1.5rem;\n\
         \x20\x20scroll-margin-inline: 1rem;\n\
         }}\n\
         [data-decky-focus]:not([data-decky-no-ring]),\n\
         {native_focus} {{\n\
         \x20\x20outline: var(--gpFocus-Outline-Width) solid var(--gpFocus-Ring) !important;\n\
         \x20\x20outline-offset: var(--gpFocus-Outline-Offset) !important;\n\
         \x20\x20box-shadow: {focus_shadow} !important;\n\
         \x20\x20border-radius: 4px;\n\
         }}",
        focus_shadow = focus_shadow,
    );

    if prefs.high_contrast {
        let _ = writeln!(
            css,
            ".Focusable,\n\
             [data-decky-focus],\n\
             button,\n\
             input,\n\
             select {{\n\
             \x20\x20border: 1px solid var(--aurora-border-subtle);\n\
             }}"
        );
    }

    if prefs.reduced_motion {
        let _ = writeln!(
            css,
            "*, *::before, *::after {{\n\
             \x20\x20transition-duration: 0ms !important;\n\
             \x20\x20animation-duration: 0ms !important;\n\
             \x20\x20scroll-behavior: auto !important;\n\
             }}"
        );
    }

    css
}

/// Deterministic, strictly bounded DOM focus walker for gamepad D-pad
/// navigation inside third-party Decky plugin web views.
///
/// Safety invariants:
/// - Zero `eval` / `Function` constructor usage.
/// - Zero network calls or external URLs.
/// - Strictly bounded DOM scan (`MAX_SCAN_NODES = 512`) so large plugin trees
///   cannot stall the renderer.
/// - Idempotent installation under `window.__auroraDeckyFocusBridge`.
#[cfg(test)]
const GAMEPAD_FOCUS_POLYFILL_JS: &str = r#"(() => {
  "use strict";
  if (window.__auroraDeckyFocusBridge) {
    return;
  }

  const MAX_SCAN_NODES = 512;
  const FOCUS_SELECTOR = '[data-decky-focus], .Focusable, button, input, select, [tabindex]';

  function isVisibleAndFocusable(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.disabled === true) return false;
    if (el.getAttribute('aria-disabled') === 'true') return false;
    if (el.getAttribute('aria-hidden') === 'true') return false;
    if (el.hasAttribute('hidden')) return false;
    const ti = el.getAttribute('tabindex');
    if (ti !== null && parseInt(ti, 10) < 0 && !el.hasAttribute('data-decky-focus') && !el.classList.contains('Focusable')) {
      return false;
    }
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }

  function collectFocusables() {
    const raw = document.querySelectorAll(FOCUS_SELECTOR);
    const limit = raw.length < MAX_SCAN_NODES ? raw.length : MAX_SCAN_NODES;
    const items = [];
    for (let i = 0; i < limit; i += 1) {
      const node = raw[i];
      if (isVisibleAndFocusable(node)) {
        items.push(node);
      }
    }
    return items;
  }

  function focusElement(el) {
    if (!el) return false;
    if (!el.hasAttribute('tabindex') && (el.hasAttribute('data-decky-focus') || el.classList.contains('Focusable'))) {
      el.setAttribute('tabindex', '0');
    }
    el.focus({ preventScroll: true });
    if (typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ block: 'nearest' });
    }
    return true;
  }

  function pickDirectional(current, items, dir) {
    const curRect = current.getBoundingClientRect();
    const cx = curRect.left + curRect.width / 2;
    const cy = curRect.top + curRect.height / 2;
    let best = null;
    let bestScore = Infinity;

    for (let i = 0; i < items.length; i += 1) {
      const cand = items[i];
      if (cand === current) continue;
      const r = cand.getBoundingClientRect();
      const tx = r.left + r.width / 2;
      const ty = r.top + r.height / 2;
      const dx = tx - cx;
      const dy = ty - cy;

      let primary = 0;
      let cross = 0;
      if (dir === 'up') {
        if (dy >= -1) continue;
        primary = -dy;
        cross = Math.abs(dx);
      } else if (dir === 'down') {
        if (dy <= 1) continue;
        primary = dy;
        cross = Math.abs(dx);
      } else if (dir === 'left') {
        if (dx >= -1) continue;
        primary = -dx;
        cross = Math.abs(dy);
      } else if (dir === 'right') {
        if (dx <= 1) continue;
        primary = dx;
        cross = Math.abs(dy);
      } else {
        continue;
      }

      const score = primary * primary + cross * cross * 4;
      if (score < bestScore) {
        bestScore = score;
        best = cand;
      }
    }
    return best;
  }

  function move(dir) {
    const items = collectFocusables();
    if (items.length === 0) return false;

    const active = document.activeElement;
    const activeIdx = items.indexOf(active);
    if (activeIdx === -1) {
      return focusElement(items[0]);
    }

    const spatial = pickDirectional(active, items, dir);
    if (spatial) {
      return focusElement(spatial);
    }

    if (dir === 'down' || dir === 'right') {
      return focusElement(items[(activeIdx + 1) % items.length]);
    }
    if (dir === 'up' || dir === 'left') {
      return focusElement(items[(activeIdx - 1 + items.length) % items.length]);
    }
    return false;
  }

  function onKeyDown(ev) {
    let dir = null;
    if (ev.key === 'ArrowUp') dir = 'up';
    else if (ev.key === 'ArrowDown') dir = 'down';
    else if (ev.key === 'ArrowLeft') dir = 'left';
    else if (ev.key === 'ArrowRight') dir = 'right';
    if (!dir) return;

    const active = document.activeElement;
    if (active && active.tagName === 'INPUT') {
      const kind = (active.getAttribute('type') || 'text').toLowerCase();
      if ((dir === 'left' || dir === 'right') && (kind === 'range' || kind === 'text' || kind === 'search' || kind === 'number')) {
        return;
      }
    }

    if (move(dir)) {
      ev.preventDefault();
    }
  }

  window.addEventListener('keydown', onKeyDown, true);
  window.__auroraDeckyFocusBridge = Object.freeze({
    version: 1,
    maxScanNodes: MAX_SCAN_NODES,
    move,
    focusFirst: () => {
      const items = collectFocusables();
      return items.length > 0 ? focusElement(items[0]) : false;
    },
  });
})();
"#;

/// Returns the deterministic, strictly bounded gamepad focus walker JS polyfill.
#[cfg(test)]
pub const fn generate_gamepad_focus_polyfill_js() -> &'static str {
    GAMEPAD_FOCUS_POLYFILL_JS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_balanced_braces(src: &str) {
        let mut depth: i32 = 0;
        for ch in src.chars() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    assert!(depth >= 0, "closing brace without matching opening brace");
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0, "unclosed braces remaining: {depth}");
    }

    fn assert_balanced_js_delimiters(src: &str) {
        let mut stack: Vec<char> = Vec::new();
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;

        for ch in src.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if in_single {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '\'' {
                    in_single = false;
                }
                continue;
            }
            if in_double {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
                continue;
            }
            match ch {
                '\'' => in_single = true,
                '"' => in_double = true,
                '{' | '(' | '[' => stack.push(ch),
                '}' => assert_eq!(stack.pop(), Some('{'), "mismatched '}}'"),
                ')' => assert_eq!(stack.pop(), Some('('), "mismatched ')'"),
                ']' => assert_eq!(stack.pop(), Some('['), "mismatched ']'"),
                _ => {}
            }
        }
        assert!(!in_single, "unterminated single-quoted JS string");
        assert!(!in_double, "unterminated double-quoted JS string");
        assert!(stack.is_empty(), "unclosed JS delimiters: {stack:?}");
    }

    #[test]
    fn steam_game_mode_emits_exact_verified_sp_css_tokens() {
        let prefs = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, false, false, 100);
        let css = generate_decky_theme_css(&prefs);

        for expected in [
            "--color-greyneutral-2: #0e141b;",
            "--color-greyneutral-3: #141a21;",
            "--color-greyneutral-6: #23262e;",
            "--gpBackground-DarkSoft: #23262e;",
            "--gpColor-Blue: #1a9fff;",
            "--gpFocus-Ring: #ffffff;",
            "--gpFocus-Ink: #0e141b;",
        ] {
            assert!(
                css.contains(expected),
                "SteamGameMode CSS missing verified sp.css token: {expected}"
            );
        }
        assert!(css.contains(".Focusable:focus"));
        assert!(css.contains("scroll-margin-block:"));
        assert_balanced_braces(&css);
    }

    #[test]
    fn w112_frame_zero_css_rejects_stale_aurora_and_uses_live_visual_preferences() {
        let ctx = egui::Context::default();
        let skin_key = egui::Id::unique("aurora_active_skin");
        let css_key = egui::Id::unique("test-live-decky-css");
        let cache_key = egui::Id::unique(VISUAL_PREF_CACHE_KEY);
        let aurora = DeckyVisualPrefs::new(DeckySkinTheme::AuroraDefault, false, false, 100);
        ctx.data_mut(|d| {
            d.insert_temp(cache_key, aurora);
            d.insert_temp(css_key, aurora.render_css_variables());
        });
        let fresh = DeckyVisualPrefs::from_ctx(&ctx, false, 100);
        assert_eq!(fresh, DeckyVisualPrefs::default());
        assert_eq!(fresh.skin, DeckySkinTheme::SteamGameMode);
        assert!(DeckyVisualPrefs::from_ctx(&ctx, true, 100).reduced_motion);
        assert!(fresh.css_for_ctx(&ctx, css_key).contains("--decky-active-skin: steam-game-mode;"));
        ctx.data_mut(|d| d.insert_temp(skin_key, ActiveSkin::AuroraDefault));
        assert_eq!(DeckyVisualPrefs::from_ctx(&ctx, false, 100), fresh);
        ctx.data_mut(|d| {
            d.insert_temp(skin_key, ActiveSkin::SteamGameMode);
            d.insert_temp(egui::Id::unique("aurora_decky_live_reduced_motion"), true);
            d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), true);
            d.insert_temp(egui::Id::unique("aurora_decky_live_scale_pct"), 125_u8);
        });
        let prefs = DeckyVisualPrefs::from_ctx(&ctx, false, 100);
        assert_eq!(prefs, DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, true, true, 125));
        let css = prefs.css_for_ctx(&ctx, css_key);
        for token in ["--decky-active-skin: steam-game-mode;", "--decky-contrast: more;",
                      "font-size: 125%;", "transition-duration: 0ms !important;"] {
            assert!(css.contains(token), "{token}");
        }
    }

    #[test]
    fn w53_from_ctx_explicit_false_restores_reduced_motion_over_stale_paint_flag() {
        let ctx = egui::Context::default();
        let motion_key = egui::Id::unique("aurora_decky_live_reduced_motion");
        let css_key = egui::Id::unique("aurora_decky_live_theme_css");
        let cache_key = egui::Id::unique(VISUAL_PREF_CACHE_KEY);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        assert!(DeckyVisualPrefs::from_ctx(&ctx, false, 125).reduced_motion);

        ctx.data_mut(|d| d.insert_temp(motion_key, true));
        let reduced = DeckyVisualPrefs::from_ctx(&ctx, false, 125);
        assert!(reduced.reduced_motion);
        let css = reduced.render_css_variables();
        assert!(css.contains("transition-duration: 0ms !important;"));
        assert!(css.contains("scroll-behavior: auto;"));
        ctx.data_mut(|d| {
            d.insert_temp(cache_key, reduced);
            d.insert_temp(css_key, css);
        });

        // The settings publisher invalidates the stylesheet but may be read by
        // Decky's background host before the native paint flag is updated.
        ctx.data_mut(|d| {
            d.insert_temp(motion_key, false);
            let _ = d.remove_temp::<String>(css_key);
        });
        assert!(crate::bigpicture::paint::is_reduced_motion_ctx(&ctx));
        let restored = DeckyVisualPrefs::from_ctx(&ctx, false, 125);
        assert!(!restored.reduced_motion);
        assert_eq!(restored.ui_scale_pct, 125);
        let css = restored.css_for_ctx(&ctx, css_key);
        assert!(css.contains("scroll-behavior: smooth;"));
        assert!(!css.contains("0ms !important;"));
        assert!(DeckyVisualPrefs::from_ctx(&ctx, true, 125).reduced_motion);

        ctx.data_mut(|d| { let _ = d.remove_temp::<bool>(motion_key); });
        assert!(DeckyVisualPrefs::from_ctx(&ctx, false, 125).reduced_motion);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, false);
        assert!(!DeckyVisualPrefs::from_ctx(&ctx, false, 125).reduced_motion);
    }

    #[test]
    fn explicit_aurora_default_binds_native_palette_cleanly() {
        let prefs = DeckyVisualPrefs::new(DeckySkinTheme::AuroraDefault, false, false, 100);
        assert_eq!(prefs.skin, DeckySkinTheme::AuroraDefault);
        assert_eq!(prefs.ui_scale_pct, 100);

        let css = generate_decky_theme_css(&prefs);
        for expected in [
            "--color-greyneutral-2: #081112;",
            "--color-greyneutral-3: #0b1718;",
            "--color-greyneutral-6: #0f1e20;",
            "--gpBackground-DarkSoft: #172d30;",
            "--gpColor-Blue: #2dd4bf;",
            "--gpFocus-Ring: #2dd4bf;",
            "--gpFocus-Ink: #04201c;",
        ] {
            assert!(
                css.contains(expected),
                "AuroraDefault CSS missing expected native token: {expected}"
            );
        }
        assert!(!css.contains("#23262e"));
        assert_balanced_braces(&css);
    }

    #[test]
    fn reduced_motion_emits_zero_ms_overrides_only_when_enabled() {
        let normal = generate_decky_theme_css(&DeckyVisualPrefs::new(
            DeckySkinTheme::SteamGameMode,
            false,
            false,
            100,
        ));
        assert!(!normal.contains("transition-duration: 0ms !important;"));
        assert!(!normal.contains("animation-duration: 0ms !important;"));
        assert!(normal.contains("scroll-behavior: smooth;"));

        let reduced = generate_decky_theme_css(&DeckyVisualPrefs::new(
            DeckySkinTheme::SteamGameMode,
            true,
            false,
            100,
        ));
        assert!(reduced.contains("transition-duration: 0ms !important;"));
        assert!(reduced.contains("animation-duration: 0ms !important;"));
        assert!(reduced.contains("scroll-behavior: auto;"));
        assert_balanced_braces(&reduced);
    }

    #[test]
    fn high_contrast_bumps_focus_outline_and_ring_contrast() {
        let standard = generate_decky_theme_css(&DeckyVisualPrefs::new(
            DeckySkinTheme::AuroraDefault,
            false,
            false,
            100,
        ));
        let high = generate_decky_theme_css(&DeckyVisualPrefs::new(
            DeckySkinTheme::AuroraDefault,
            false,
            true,
            100,
        ));

        assert!(standard.contains("--gpFocus-Outline-Width: 2px;"));
        assert!(standard.contains("--gpFocus-Outline-Offset: 2px;"));
        assert!(high.contains("--gpFocus-Outline-Width: 4px;"));
        assert!(high.contains("--gpFocus-Outline-Offset: 3px;"));
        assert!(high.contains("--gpFocus-Ring: #ffffff;"));
        assert!(high.contains("0 0 0 6px #ffffff"));
        assert_balanced_braces(&standard);
        assert_balanced_braces(&high);
    }

    #[test]
    fn ui_scale_pct_is_clamped_to_100_through_150() {
        let too_low = DeckyVisualPrefs {
            skin: DeckySkinTheme::SteamGameMode,
            reduced_motion: false,
            high_contrast: false,
            ui_scale_pct: 40,
        };
        assert_eq!(too_low.clamped_ui_scale_pct(), 100);
        let low_css = generate_decky_theme_css(&too_low);
        assert!(low_css.contains("--aurora-ui-scale-pct: 100%;"));
        assert!(low_css.contains("--aurora-ui-scale: 1.00;"));
        assert!(low_css.contains("font-size: 100%;"));

        let mid = DeckyVisualPrefs::new(DeckySkinTheme::AuroraDefault, false, false, 125);
        assert_eq!(mid.ui_scale_pct, 125);
        let mid_css = generate_decky_theme_css(&mid);
        assert!(mid_css.contains("--aurora-ui-scale-pct: 125%;"));
        assert!(mid_css.contains("--aurora-ui-scale: 1.25;"));
        assert!(mid_css.contains("font-size: 125%;"));

        let too_high = DeckyVisualPrefs {
            skin: DeckySkinTheme::AuroraDefault,
            reduced_motion: false,
            high_contrast: false,
            ui_scale_pct: 255,
        };
        assert_eq!(too_high.clamped_ui_scale_pct(), 150);
        let high_css = generate_decky_theme_css(&too_high);
        assert!(high_css.contains("--aurora-ui-scale-pct: 150%;"));
        assert!(high_css.contains("--aurora-ui-scale: 1.50;"));
        assert!(high_css.contains("font-size: 150%;"));
    }

    #[test]
    fn live_aliases_have_one_canonical_source_in_each_skin() {
        for skin in [DeckySkinTheme::SteamGameMode, DeckySkinTheme::AuroraDefault] {
            let css = DeckyVisualPrefs::new(skin, true, true, 125).render_css_variables();
            for (alias, target) in [
                ("--dfl-surface-hover", "--decky-surface-hover"), ("--dfl-accent-hi", "--decky-accent-hi"),
                ("--dfl-contrast", "--decky-contrast"), ("--dfl-active-skin", "--decky-active-skin"),
                ("--decky-ui-scale", "--aurora-ui-scale"), ("--dfl-focus-outline-width", "--gpFocus-Outline-Width"),
                ("--dfl-focus-outline-offset", "--gpFocus-Outline-Offset"),
            ] {
                assert_eq!(css.matches(&format!("{alias}: var({target});")[..]).count(), 1);
                assert_eq!(css.matches(&format!("{target}: ")[..]).count(), 1);
            }
        }
    }

    #[test]
    fn all_pref_combinations_have_balanced_css_braces() {
        for skin in [DeckySkinTheme::AuroraDefault, DeckySkinTheme::SteamGameMode] {
            for reduced_motion in [false, true] {
                for high_contrast in [false, true] {
                    for scale in [0u8, 100, 120, 150, 220] {
                        let prefs = DeckyVisualPrefs {
                            skin,
                            reduced_motion,
                            high_contrast,
                            ui_scale_pct: scale,
                        };
                        let css = generate_decky_theme_css(&prefs);
                        assert_balanced_braces(&css);
                    }
                }
            }
        }
    }

    #[test]
    fn gamepad_focus_polyfill_js_enforces_safety_and_navigation_invariants() {
        let js = generate_gamepad_focus_polyfill_js();
        assert!(!js.is_empty());
        assert!(js.contains("\"use strict\";"));
        assert!(js.contains("MAX_SCAN_NODES = 512"));
        assert!(js.contains("data-decky-focus"));
        assert!(js.contains(".Focusable"));
        assert!(js.contains("button, input, select, [tabindex]"));
        assert!(js.contains("scrollIntoView({ block: 'nearest' })"));
        assert!(js.contains("window.__auroraDeckyFocusBridge"));

        // Strict safety invariants: zero dynamic code execution, zero network I/O,
        // zero unsafe HTML sinks.
        for forbidden in [
            "eval(",
            "new Function",
            "Function(",
            "fetch(",
            "XMLHttpRequest",
            "WebSocket",
            "sendBeacon",
            "http://",
            "https://",
            "ws://",
            "wss://",
            "innerHTML",
            "outerHTML",
            "document.write",
            "import(",
        ] {
            assert!(
                !js.contains(forbidden),
                "gamepad focus polyfill must not contain forbidden primitive: {forbidden}"
            );
        }

        assert_balanced_js_delimiters(js);
    }

    #[test]
    fn accessibility_gutter_tracks_both_live_skins_without_double_scaling() {
        for skin in [DeckySkinTheme::SteamGameMode, DeckySkinTheme::AuroraDefault] {
            let css = DeckyVisualPrefs::new(skin, true, true, 150).render_css_variables();
            assert_eq!(css.matches("font-size: 150%").count(), 1);
            assert!(css.contains("scroll-padding-block: 1rem"));
            assert!(css.contains("scroll-margin-block: 1.5rem"));
            assert!(css.contains("padding-block-end: calc(1rem + var(--gpFocus-Outline-Width) + var(--gpFocus-Outline-Offset))"));
        }
    }

    #[test]
    fn virtual_focus_gets_the_skin_ring_and_shadow_without_native_focus() {
        for skin in [DeckySkinTheme::SteamGameMode, DeckySkinTheme::AuroraDefault] {
            for high_contrast in [false, true] {
                let css = DeckyVisualPrefs::new(skin, false, high_contrast, 100).render_css_variables();
                let (selectors, body) = css.split('}').filter_map(|rule| rule.split_once('{'))
                    .find(|(head, _)| head.split(',').any(|s| s.trim() == "[data-decky-focus]:not([data-decky-no-ring])"))
                    .expect("virtual focus must work without :focus or :focus-visible");
                assert!(selectors.contains(".Focusable:focus"));
                assert!(selectors.split(',').all(|s| s.trim().ends_with(":not([data-decky-no-ring])")));
                // Check every native-focus rule, not just the shared virtual ring block.
                for (head, declarations) in css.split('}').filter_map(|rule| rule.split_once('{')) {
                    if head.contains(":focus") || head.contains("[data-decky-focus]") {
                        assert!(!declarations.contains("position:"), "{head}");
                        assert!(!declarations.contains("z-index:"), "{head}");
                    }
                }
                assert!(body.contains("outline: var(--gpFocus-Outline-Width) solid var(--gpFocus-Ring) !important;"));
                assert!(body.contains("outline-offset: var(--gpFocus-Outline-Offset) !important;"));
                assert!(body.contains("box-shadow: 0 0 0"));
                assert_balanced_braces(&css);
            }
        }
    }

    #[test]
    fn legacy_json_first_frame_reconnect_and_rescale_keep_steam_css() {
        use crate::bigpicture::steam_skin_switch::{
            ACTIVE_SKIN_CTX_KEY, SkinPreferenceStore, publish_active_skin,
        };

        let store = SkinPreferenceStore::from_json(
            r#"{"schema_version":1,"active_skin":"aurora_default"}"#,
        )
        .unwrap();
        assert_eq!(store.active_skin(), ActiveSkin::SteamGameMode);

        let css_key = egui::Id::unique("test-decky-reconnect-css");
        let cache_key = egui::Id::unique(VISUAL_PREF_CACHE_KEY);
        let first = egui::Context::default();
        publish_active_skin(&first, store.active_skin());
        let first_prefs = DeckyVisualPrefs::from_ctx(&first, false, 100);
        assert_eq!(
            first_prefs,
            DeckyVisualPrefs::from_active_skin(store.active_skin(), false, false, 100)
        );
        let initial_css = first_prefs.css_for_ctx(&first, css_key);
        assert!(initial_css.contains("--decky-active-skin: steam-game-mode;"));
        assert!(initial_css.contains("--decky-bg: #0e141b;"));
        assert!(initial_css.contains("--dfl-accent: #1a9fff;"));

        let reconnected = egui::Context::default();
        let legacy = DeckyVisualPrefs::new(DeckySkinTheme::AuroraDefault, false, false, 100);
        reconnected.data_mut(|d| {
            d.insert_temp(egui::Id::unique(ACTIVE_SKIN_CTX_KEY), ActiveSkin::AuroraDefault);
            d.insert_temp(cache_key, legacy);
            d.insert_temp(css_key, legacy.render_css_variables());
        });
        let reconnect_prefs = DeckyVisualPrefs::from_ctx(&reconnected, false, 100);
        assert_eq!(reconnect_prefs.css_for_ctx(&reconnected, css_key), initial_css);
        reconnected.data_mut(|d| {
            d.insert_temp(cache_key, reconnect_prefs);
            d.insert_temp(css_key, initial_css.clone());
            d.insert_temp(egui::Id::unique("aurora_decky_live_reduced_motion"), true);
            d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), true);
        });
        for (pct, scale) in [(125u8, "1.25"), (150, "1.50"), (100, "1.00")] {
            reconnected.data_mut(|d| {
                d.insert_temp(egui::Id::unique("aurora_decky_live_scale_pct"), pct);
            });
            let prefs = DeckyVisualPrefs::from_ctx(&reconnected, false, 100);
            let css = prefs.css_for_ctx(&reconnected, css_key);
            assert_eq!(
                css,
                DeckyVisualPrefs::from_active_skin(ActiveSkin::AuroraDefault, true, true, pct)
                    .render_css_variables()
            );
            assert!(css.contains("--decky-active-skin: steam-game-mode;"));
            assert!(!css.contains("--decky-active-skin: aurora-default;"));
            assert!(css.contains("--decky-contrast: more;"));
            assert!(css.contains("transition-duration: 0ms !important;"));
            assert!(css.contains(&format!("--aurora-ui-scale: {scale};")));
            assert_eq!(css.matches(&format!("font-size: {pct}%;")).count(), 1);
            assert!(css.contains("body { font-size: inherit; }"));
            assert!(css.contains(":focus-visible") && css.contains("solid var(--gpFocus-Ring)"));
            assert!(!css.contains("outline: none"));
            reconnected.data_mut(|d| {
                d.insert_temp(cache_key, prefs);
                d.insert_temp(css_key, css);
            });
        }
    }

    #[test]
    fn live_adapter_never_maps_compatibility_token_to_aurora_css() {
        let legacy = DeckyVisualPrefs::from_active_skin(ActiveSkin::AuroraDefault, false, false, 100);
        assert_eq!(legacy, DeckyVisualPrefs::default());
        let css = legacy.render_css_variables();
        assert!(css.contains("--decky-bg: #0e141b;"));
        assert!(css.contains("--decky-accent: #1a9fff;"));
        assert!(css.contains("--dfl-surface: #23262e;"));
        assert!(!css.contains("#2dd4bf"));
        assert_balanced_braces(&css);

        let steam = DeckyVisualPrefs::from_active_skin(ActiveSkin::SteamGameMode, true, false, 115);
        assert_eq!(steam.skin, DeckySkinTheme::SteamGameMode);
        assert_eq!(steam.ui_scale_pct, 115);
        let steam_css = steam.render_css_variables();
        assert!(steam_css.contains("--decky-bg: #0e141b;"));
        assert!(steam_css.contains("--decky-surface-elevated: #23262e;"));
        assert!(steam_css.contains("--decky-accent: #1a9fff;"));
        assert!(steam_css.contains("--dfl-surface: #23262e;"));
        assert!(steam_css.contains("--dfl-focus-ring: #ffffff;"));
        assert!(steam_css.contains("--gpSystemLightestGrey: #b8bcbf;"));
        assert!(steam_css.contains("transition-duration: 0ms !important;"));
        assert_balanced_braces(&steam_css);
    }
    #[test]
    fn m49w_live_theme_reader_recovers_across_preview_cancel_and_cache_rebuild() {
        let ctx = egui::Context::default();
        let reader = ctx.clone();
        let initial_style = ctx.global_style();
        let cache_key = egui::Id::unique(VISUAL_PREF_CACHE_KEY);
        let css_key = egui::Id::unique("aurora_decky_live_theme_css");
        let contrast_key = egui::Id::unique("aurora_decky_live_high_contrast");
        let scale_key = egui::Id::unique("aurora_decky_live_scale_pct");
        let current = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, false, false, 125);
        let current_css = current.render_css_variables();
        let cached_current = format!("{current_css}/* committed, matching cache */");
        let publish = |prefs, css| {
            ctx.data_mut(|d| {
                d.insert_temp(cache_key, prefs);
                d.insert_temp(css_key, css);
            });
        };
        let read = |instant_menus| {
            let prefs = DeckyVisualPrefs::from_ctx(&reader, instant_menus, 100);
            let css = prefs.css_for_ctx(&reader, css_key);
            assert_eq!(prefs.skin, DeckySkinTheme::SteamGameMode);
            assert_eq!(css.matches("--decky-active-skin: steam-game-mode;").count(), 1);
            assert!(!css.contains("--decky-active-skin: aurora-default;"));
            assert!(std::sync::Arc::ptr_eq(&initial_style, &reader.global_style()));
            (prefs, css)
        };

        ctx.data_mut(|d| d.insert_temp(scale_key, 125_u8));
        publish(current, cached_current.clone());
        assert_eq!(read(false), (current, cached_current.clone()));

        // A live high-contrast preview at the same effective scale/motion is
        // a different stylesheet even before the drawer rebuilds its cache.
        ctx.data_mut(|d| d.insert_temp(contrast_key, true));
        let (preview, preview_css) = read(false);
        assert_eq!(preview, DeckyVisualPrefs { high_contrast: true, ..current });
        assert_eq!(preview_css, preview.render_css_variables());
        assert!(preview_css.contains("--gpFocus-Outline-Width: 4px;"));
        assert!(!preview_css.contains("committed, matching cache"));
        publish(preview, preview_css);

        // Model the retained native Context at a plug-in detach/reload
        // boundary: Cancel restored the live tuple but CSS is gone and the
        // separately stored old preview key is still present.
        ctx.data_mut(|d| {
            d.insert_temp(contrast_key, false);
            let _ = d.remove_temp::<String>(css_key);
        });
        assert_eq!(ctx.data(|d| d.get_temp::<DeckyVisualPrefs>(cache_key)), Some(preview));
        assert_eq!(read(false), (current, current_css.clone()));
        // A stale stylesheet beside an apparently valid old key cannot take
        // precedence over the restored tuple as another reader is created.
        publish(preview, preview.render_css_variables());
        assert_eq!(read(false), (current, current_css.clone()));
        publish(current, cached_current.clone());
        assert_eq!(read(false), (current, cached_current.clone()));

        // Defensive clamping at the bridge is not a settings write: a
        // malformed synthetic snapshot cannot re-enable the legacy skin or
        // persist a different native style or preference tuple.
        for (raw, expected) in [(0_u8, 100_u8), (u8::MAX, 150_u8)] {
            ctx.data_mut(|d| d.insert_temp(scale_key, raw));
            let (bounded, css) = read(false);
            assert_eq!(bounded, DeckyVisualPrefs { ui_scale_pct: expected, ..current });
            assert_eq!(css, bounded.render_css_variables());
            assert_eq!(css.matches(&format!("font-size: {expected}%;")).count(), 1);
            assert_eq!(ctx.data(|d| d.get_temp::<u8>(scale_key)), Some(raw));
            assert_eq!(ctx.data(|d| d.get_temp::<String>(css_key)), Some(cached_current.clone()));
        }
        ctx.data_mut(|d| d.insert_temp(scale_key, 125_u8));
        assert_eq!(read(false), (current, cached_current));
    }

    #[test]
    fn changed_visual_cache_during_plugin_return_never_leaks_into_native_style() {
        let ctx = egui::Context::default();
        let normal = DeckyVisualPrefs::default();
        let enlarged = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, true, true, 150);
        let cache_key = egui::Id::unique(VISUAL_PREF_CACHE_KEY);
        let css_key = egui::Id::unique("aurora_decky_live_theme_css");
        let motion_key = egui::Id::unique("aurora_decky_live_reduced_motion");
        let contrast_key = egui::Id::unique("aurora_decky_live_high_contrast");
        let scale_key = egui::Id::unique("aurora_decky_live_scale_pct");
        let native_style = ctx.global_style();
        let normal_css = normal.render_css_variables();

        let read = |ctx: &egui::Context| {
            DeckyVisualPrefs::from_ctx(ctx, false, 100).css_for_ctx(ctx, css_key)
        };
        assert_eq!(read(&ctx), normal_css);

        let enlarged_cached = format!("{}/* matching cache */", enlarged.render_css_variables());
        ctx.data_mut(|d| {
            d.insert_temp(cache_key, enlarged);
            d.insert_temp(css_key, enlarged_cached.clone());
            d.insert_temp(motion_key, true);
            d.insert_temp(contrast_key, true);
            d.insert_temp(scale_key, 150_u8);
        });
        assert_eq!(read(&ctx), enlarged_cached);
        assert!(enlarged_cached.contains("font-size: 150%;"));
        assert!(enlarged_cached.contains("--gpFocus-Outline-Width: 4px;"));
        assert!(enlarged_cached.contains("--gpFocus-Ring: #ffffff;"));
        assert!(enlarged_cached.contains("transition-duration: 0ms !important;"));
        assert!(std::sync::Arc::ptr_eq(&native_style, &ctx.global_style()));

        // The host reads in between the settings update and the drawer's
        // next publish. The previous CSS is still present but is not current.
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        ctx.data_mut(|d| {
            d.insert_temp(motion_key, false);
            d.insert_temp(contrast_key, false);
            d.insert_temp(scale_key, 100_u8);
        });
        assert_eq!(read(&ctx), normal_css);
        assert_eq!(ctx.data(|d| d.get_temp::<String>(css_key)), Some(enlarged_cached.clone()));
        assert!(normal_css.contains("font-size: 100%;"));
        assert!(normal_css.contains("--gpFocus-Outline-Width: 2px;"));
        assert!(normal_css.contains("--gpFocus-Ink: #0e141b;"));
        assert!(normal_css.contains("scroll-behavior: smooth;"));
        assert!(!normal_css.contains("0ms !important;"));
        assert!(std::sync::Arc::ptr_eq(&native_style, &ctx.global_style()));

        // A newly created secondary context must not reuse orphaned CSS
        // without the corresponding full preference key.
        let reconnected = egui::Context::default();
        let reconnected_style = reconnected.global_style();
        reconnected.data_mut(|d| d.insert_temp(css_key, enlarged_cached));
        assert_eq!(read(&reconnected), normal_css);
        assert!(std::sync::Arc::ptr_eq(&reconnected_style, &reconnected.global_style()));
    }

}
