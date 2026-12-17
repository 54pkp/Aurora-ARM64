//! Steam Deck Game Mode OSK multi-layout model, sensitive-field guards, and
//! deterministic variable-width grid navigation.
//!
//! This module is intentionally self-contained (zero external crate
//! dependencies) so layout planes, language-mode safety (`C08.12-14`), focus
//! projection across uneven rows, and Pinyin preedit reset rules can be
//! reasoned about and unit-tested independently of rendering state.

#![allow(dead_code)]

/// Steam Deck Game Mode OSK layout planes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum OskPlane {
    /// Primary lowercase alphabetic plane (QWERTY / JCUKEN).
    #[default]
    Alpha,
    /// Shifted uppercase & secondary-punctuation plane.
    Shift,
    /// Symbols & extended punctuation plane.
    Symbols,
    /// Compact numeric keypad plane.
    NumPad,
    /// Master-keyboard function (`F1`–`F12`) and navigation keys plane.
    FunctionKeys,
    /// Curated tofu-safe emoticon and symbol picker plane.
    Emoji,
}

impl OskPlane {
    /// All six supported Steam Deck OSK layout planes in canonical order.
    pub(crate) const ALL: [OskPlane; 6] = [
        OskPlane::Alpha,
        OskPlane::Shift,
        OskPlane::Symbols,
        OskPlane::NumPad,
        OskPlane::FunctionKeys,
        OskPlane::Emoji,
    ];

    /// Short caption used on plane-toggle keys and status badges.
    pub(crate) const fn badge(self) -> &'static str {
        match self {
            OskPlane::Alpha => "ABC",
            OskPlane::Shift => "SHIFT",
            OskPlane::Symbols => "#+=",
            OskPlane::NumPad => "123",
            OskPlane::FunctionKeys => "Fn",
            OskPlane::Emoji => ":)",
        }
    }
}

/// Language / IME input modes for the Game Mode OSK.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum OskLangMode {
    /// Simplified Chinese Pinyin composition on a QWERTY base grid.
    ZhPinyin,
    /// English US QWERTY direct input.
    #[default]
    EnQwerty,
    /// Russian JCUKEN (ЙЦУКЕН) direct input.
    RuJcuken,
}

impl OskLangMode {
    /// All language input modes in canonical cycle order for non-sensitive fields.
    pub(crate) const ALL: [OskLangMode; 3] = [
        OskLangMode::ZhPinyin,
        OskLangMode::EnQwerty,
        OskLangMode::RuJcuken,
    ];

    /// Short caption shown on the language-switch key.
    pub(crate) const fn badge(self) -> &'static str {
        match self {
            OskLangMode::ZhPinyin => "拼",
            OskLangMode::EnQwerty => "EN",
            OskLangMode::RuJcuken => "RU",
        }
    }

    /// Returns whether this language mode is permitted for the active field.
    ///
    /// Sensitive fields (`sensitive_field == true`, e.g. password / PIN / Steam
    /// Guard inputs) unconditionally block `ZhPinyin` to preserve `C08.12-14`.
    pub(crate) const fn is_allowed(self, sensitive_field: bool) -> bool {
        !(sensitive_field && matches!(self, OskLangMode::ZhPinyin))
    }

    /// Coerces an unpermitted mode into a safe mode for the active field.
    ///
    /// When `sensitive_field == true`, `ZhPinyin` is unconditionally mapped to
    /// `EnQwerty`; `EnQwerty` and `RuJcuken` pass through unchanged.
    pub(crate) const fn sanitize(self, sensitive_field: bool) -> Self {
        if self.is_allowed(sensitive_field) {
            self
        } else {
            OskLangMode::EnQwerty
        }
    }

    /// Advances to the next language mode in cycle order.
    ///
    /// - Non-sensitive fields: `ZhPinyin -> EnQwerty -> RuJcuken -> ZhPinyin`.
    /// - Sensitive fields (`C08.12-14`): strictly `EnQwerty <-> RuJcuken`
    ///   (`ZhPinyin` is blocked unconditionally and never returned).
    pub(crate) const fn next(self, sensitive_field: bool) -> Self {
        if sensitive_field {
            match self {
                OskLangMode::EnQwerty => OskLangMode::RuJcuken,
                OskLangMode::RuJcuken | OskLangMode::ZhPinyin => OskLangMode::EnQwerty,
            }
        } else {
            match self {
                OskLangMode::ZhPinyin => OskLangMode::EnQwerty,
                OskLangMode::EnQwerty => OskLangMode::RuJcuken,
                OskLangMode::RuJcuken => OskLangMode::ZhPinyin,
            }
        }
    }

    /// Steps backward to the previous language mode in cycle order.
    ///
    /// - Non-sensitive fields: `ZhPinyin -> RuJcuken -> EnQwerty -> ZhPinyin`.
    /// - Sensitive fields (`C08.12-14`): strictly `EnQwerty <-> RuJcuken`
    ///   (`ZhPinyin` is blocked unconditionally and never returned).
    pub(crate) const fn prev(self, sensitive_field: bool) -> Self {
        if sensitive_field {
            match self {
                OskLangMode::EnQwerty => OskLangMode::RuJcuken,
                OskLangMode::RuJcuken | OskLangMode::ZhPinyin => OskLangMode::EnQwerty,
            }
        } else {
            match self {
                OskLangMode::ZhPinyin => OskLangMode::RuJcuken,
                OskLangMode::EnQwerty => OskLangMode::ZhPinyin,
                OskLangMode::RuJcuken => OskLangMode::EnQwerty,
            }
        }
    }
}

/// Cardinal D-pad / keyboard focus navigation direction within an OSK grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NavDir {
    Up,
    Down,
    Left,
    Right,
}

/// Edge behavior when navigating past the first or last cell along an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EdgeBehavior {
    /// Wrap from the last item to the first (and vice versa).
    Wrap,
    /// Stay on the boundary item.
    Clamp,
}

/// Axis wrap/clamp rules for grid navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NavPolicy {
    pub(crate) horizontal: EdgeBehavior,
    pub(crate) vertical: EdgeBehavior,
}

impl NavPolicy {
    /// Default Steam Deck Game Mode OSK navigation policy:
    /// horizontal wraps within each row for fast typing; vertical clamps at
    /// the top and bottom rows.
    pub(crate) const STEAM_DECK: Self = Self {
        horizontal: EdgeBehavior::Wrap,
        vertical: EdgeBehavior::Clamp,
    };

    /// Fully clamped navigation (no wrap on either axis).
    pub(crate) const CLAMP_ALL: Self = Self {
        horizontal: EdgeBehavior::Clamp,
        vertical: EdgeBehavior::Clamp,
    };

    /// Fully wrapped navigation (wrap on both axes).
    pub(crate) const WRAP_ALL: Self = Self {
        horizontal: EdgeBehavior::Wrap,
        vertical: EdgeBehavior::Wrap,
    };
}

impl Default for NavPolicy {
    fn default() -> Self {
        Self::STEAM_DECK
    }
}

/// Logical action produced when activating a key on an OSK layout plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum KeyAction {
    Char(char),
    Text(&'static str),
    Space,
    Backspace,
    Delete,
    Enter,
    Tab,
    Escape,
    Shift,
    SwitchPlane(OskPlane),
    CycleLang,
    FunctionKey(u8),
    Nav(NavDir),
    Home,
    End,
    PageUp,
    PageDown,
}

/// A single key cell in an OSK layout row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OskKey {
    pub(crate) label: &'static str,
    pub(crate) action: KeyAction,
    /// Relative horizontal width in grid units (always `>= 1`).
    pub(crate) span: u8,
}

const fn ch(label: &'static str, c: char) -> OskKey {
    OskKey {
        label,
        action: KeyAction::Char(c),
        span: 1,
    }
}

const fn key(label: &'static str, action: KeyAction, span: u8) -> OskKey {
    OskKey {
        label,
        action,
        span,
    }
}

/// Shared bottom control row for `Alpha`, `Shift`, and `Symbols` planes.
/// Total width = 2 + 2 + 4 + 1 + 1 + 2 = 12 units.
const BOTTOM_ROW_ALPHA: &[OskKey] = &[
    key("#+=", KeyAction::SwitchPlane(OskPlane::Symbols), 2),
    key("LANG", KeyAction::CycleLang, 2),
    key("SPACE", KeyAction::Space, 4),
    key("123", KeyAction::SwitchPlane(OskPlane::NumPad), 1),
    key("Fn", KeyAction::SwitchPlane(OskPlane::FunctionKeys), 1),
    key("ENTER", KeyAction::Enter, 2),
];

const BOTTOM_ROW_SYMBOLS: &[OskKey] = &[
    key("ABC", KeyAction::SwitchPlane(OskPlane::Alpha), 2),
    key("LANG", KeyAction::CycleLang, 2),
    key("SPACE", KeyAction::Space, 4),
    key("123", KeyAction::SwitchPlane(OskPlane::NumPad), 1),
    key("Fn", KeyAction::SwitchPlane(OskPlane::FunctionKeys), 1),
    key("ENTER", KeyAction::Enter, 2),
];

// --- English QWERTY (also base grid for ZhPinyin) ---

const EN_ALPHA_R0: &[OskKey] = &[
    ch("1", '1'), ch("2", '2'), ch("3", '3'), ch("4", '4'), ch("5", '5'),
    ch("6", '6'), ch("7", '7'), ch("8", '8'), ch("9", '9'), ch("0", '0'),
];
const EN_ALPHA_R1: &[OskKey] = &[
    ch("q", 'q'), ch("w", 'w'), ch("e", 'e'), ch("r", 'r'), ch("t", 't'),
    ch("y", 'y'), ch("u", 'u'), ch("i", 'i'), ch("o", 'o'), ch("p", 'p'),
];
const EN_ALPHA_R2: &[OskKey] = &[
    ch("a", 'a'), ch("s", 's'), ch("d", 'd'), ch("f", 'f'), ch("g", 'g'),
    ch("h", 'h'), ch("j", 'j'), ch("k", 'k'), ch("l", 'l'), ch("'", '\''),
];
const EN_ALPHA_R3: &[OskKey] = &[
    key("SHIFT", KeyAction::Shift, 2),
    ch("z", 'z'), ch("x", 'x'), ch("c", 'c'), ch("v", 'v'), ch("b", 'b'),
    ch("n", 'n'), ch("m", 'm'), ch(".", '.'),
    key("BKSP", KeyAction::Backspace, 2),
];

const GRID_EN_ALPHA: &[&[OskKey]] = &[
    EN_ALPHA_R0,
    EN_ALPHA_R1,
    EN_ALPHA_R2,
    EN_ALPHA_R3,
    BOTTOM_ROW_ALPHA,
];

const EN_SHIFT_R0: &[OskKey] = &[
    ch("!", '!'), ch("@", '@'), ch("#", '#'), ch("$", '$'), ch("%", '%'),
    ch("^", '^'), ch("&", '&'), ch("*", '*'), ch("(", '('), ch(")", ')'),
];
const EN_SHIFT_R1: &[OskKey] = &[
    ch("Q", 'Q'), ch("W", 'W'), ch("E", 'E'), ch("R", 'R'), ch("T", 'T'),
    ch("Y", 'Y'), ch("U", 'U'), ch("I", 'I'), ch("O", 'O'), ch("P", 'P'),
];
const EN_SHIFT_R2: &[OskKey] = &[
    ch("A", 'A'), ch("S", 'S'), ch("D", 'D'), ch("F", 'F'), ch("G", 'G'),
    ch("H", 'H'), ch("J", 'J'), ch("K", 'K'), ch("L", 'L'), ch("\"", '"'),
];
const EN_SHIFT_R3: &[OskKey] = &[
    key("SHIFT", KeyAction::Shift, 2),
    ch("Z", 'Z'), ch("X", 'X'), ch("C", 'C'), ch("V", 'V'), ch("B", 'B'),
    ch("N", 'N'), ch("M", 'M'), ch("?", '?'),
    key("BKSP", KeyAction::Backspace, 2),
];

const GRID_EN_SHIFT: &[&[OskKey]] = &[
    EN_SHIFT_R0,
    EN_SHIFT_R1,
    EN_SHIFT_R2,
    EN_SHIFT_R3,
    BOTTOM_ROW_ALPHA,
];

// --- Russian JCUKEN ---

const RU_ALPHA_R0: &[OskKey] = &[
    ch("1", '1'), ch("2", '2'), ch("3", '3'), ch("4", '4'), ch("5", '5'),
    ch("6", '6'), ch("7", '7'), ch("8", '8'), ch("9", '9'), ch("0", '0'),
    ch("-", '-'),
];
const RU_ALPHA_R1: &[OskKey] = &[
    ch("й", 'й'), ch("ц", 'ц'), ch("у", 'у'), ch("к", 'к'), ch("е", 'е'),
    ch("н", 'н'), ch("г", 'г'), ch("ш", 'ш'), ch("щ", 'щ'), ch("з", 'з'),
    ch("х", 'х'),
];
const RU_ALPHA_R2: &[OskKey] = &[
    ch("ф", 'ф'), ch("ы", 'ы'), ch("в", 'в'), ch("а", 'а'), ch("п", 'п'),
    ch("р", 'р'), ch("о", 'о'), ch("л", 'л'), ch("д", 'д'), ch("ж", 'ж'),
    ch("э", 'э'),
];
const RU_ALPHA_R3: &[OskKey] = &[
    key("SHIFT", KeyAction::Shift, 2),
    ch("я", 'я'), ch("ч", 'ч'), ch("с", 'с'), ch("м", 'м'), ch("и", 'и'),
    ch("т", 'т'), ch("ь", 'ь'), ch("б", 'б'), ch("ю", 'ю'), ch("ъ", 'ъ'),
    ch("ё", 'ё'),
    key("BKSP", KeyAction::Backspace, 2),
];

const GRID_RU_ALPHA: &[&[OskKey]] = &[
    RU_ALPHA_R0,
    RU_ALPHA_R1,
    RU_ALPHA_R2,
    RU_ALPHA_R3,
    BOTTOM_ROW_ALPHA,
];

const RU_SHIFT_R0: &[OskKey] = &[
    ch("!", '!'), ch("\"", '"'), ch("№", '№'), ch(";", ';'), ch("%", '%'),
    ch(":", ':'), ch("?", '?'), ch("*", '*'), ch("(", '('), ch(")", ')'),
    ch("_", '_'),
];
const RU_SHIFT_R1: &[OskKey] = &[
    ch("Й", 'Й'), ch("Ц", 'Ц'), ch("У", 'У'), ch("К", 'К'), ch("Е", 'Е'),
    ch("Н", 'Н'), ch("Г", 'Г'), ch("Ш", 'Ш'), ch("Щ", 'Щ'), ch("З", 'З'),
    ch("Х", 'Х'),
];
const RU_SHIFT_R2: &[OskKey] = &[
    ch("Ф", 'Ф'), ch("Ы", 'Ы'), ch("В", 'В'), ch("А", 'А'), ch("П", 'П'),
    ch("Р", 'Р'), ch("О", 'О'), ch("Л", 'Л'), ch("Д", 'Д'), ch("Ж", 'Ж'),
    ch("Э", 'Э'),
];
const RU_SHIFT_R3: &[OskKey] = &[
    key("SHIFT", KeyAction::Shift, 2),
    ch("Я", 'Я'), ch("Ч", 'Ч'), ch("С", 'С'), ch("М", 'М'), ch("И", 'И'),
    ch("Т", 'Т'), ch("Ь", 'Ь'), ch("Б", 'Б'), ch("Ю", 'Ю'), ch("Ъ", 'Ъ'),
    ch("Ё", 'Ё'),
    key("BKSP", KeyAction::Backspace, 2),
];

const GRID_RU_SHIFT: &[&[OskKey]] = &[
    RU_SHIFT_R0,
    RU_SHIFT_R1,
    RU_SHIFT_R2,
    RU_SHIFT_R3,
    BOTTOM_ROW_ALPHA,
];

// --- Symbols plane ---

const SYM_R0: &[OskKey] = &[
    ch("!", '!'), ch("@", '@'), ch("#", '#'), ch("$", '$'), ch("%", '%'),
    ch("^", '^'), ch("&", '&'), ch("*", '*'), ch("(", '('), ch(")", ')'),
];
const SYM_R1: &[OskKey] = &[
    ch("-", '-'), ch("_", '_'), ch("=", '='), ch("+", '+'), ch("[", '['),
    ch("]", ']'), ch("{", '{'), ch("}", '}'), ch(";", ';'), ch(":", ':'),
];
const SYM_R2: &[OskKey] = &[
    ch("/", '/'), ch("?", '?'), ch(",", ','), ch(".", '.'), ch("<", '<'),
    ch(">", '>'), ch("'", '\''), ch("\"", '"'), ch("~", '~'), ch("`", '`'),
];
const SYM_R3: &[OskKey] = &[
    key("ABC", KeyAction::SwitchPlane(OskPlane::Alpha), 2),
    ch("|", '|'), ch("\\", '\\'), ch("€", '€'), ch("£", '£'), ch("¥", '¥'),
    ch("°", '°'), ch("•", '•'), ch("·", '·'),
    key("BKSP", KeyAction::Backspace, 2),
];

const GRID_SYMBOLS: &[&[OskKey]] = &[
    SYM_R0,
    SYM_R1,
    SYM_R2,
    SYM_R3,
    BOTTOM_ROW_SYMBOLS,
];

// --- NumPad plane ---

const NUM_R0: &[OskKey] = &[
    ch("7", '7'), ch("8", '8'), ch("9", '9'), key("BKSP", KeyAction::Backspace, 1),
];
const NUM_R1: &[OskKey] = &[
    ch("4", '4'), ch("5", '5'), ch("6", '6'), ch("-", '-'),
];
const NUM_R2: &[OskKey] = &[
    ch("1", '1'), ch("2", '2'), ch("3", '3'), ch("+", '+'),
];
const NUM_R3: &[OskKey] = &[
    key("0", KeyAction::Char('0'), 2),
    ch(".", '.'),
    key("ENTER", KeyAction::Enter, 2),
];
const NUM_R4: &[OskKey] = &[
    key("ABC", KeyAction::SwitchPlane(OskPlane::Alpha), 2),
    key("#+=", KeyAction::SwitchPlane(OskPlane::Symbols), 1),
    key("LANG", KeyAction::CycleLang, 1),
    key("Fn", KeyAction::SwitchPlane(OskPlane::FunctionKeys), 1),
];

const GRID_NUMPAD: &[&[OskKey]] = &[NUM_R0, NUM_R1, NUM_R2, NUM_R3, NUM_R4];

// --- FunctionKeys plane (F1-F12 + editing/navigation) ---

const FN_R0: &[OskKey] = &[
    key("F1", KeyAction::FunctionKey(1), 1),
    key("F2", KeyAction::FunctionKey(2), 1),
    key("F3", KeyAction::FunctionKey(3), 1),
    key("F4", KeyAction::FunctionKey(4), 1),
    key("F5", KeyAction::FunctionKey(5), 1),
    key("F6", KeyAction::FunctionKey(6), 1),
];
const FN_R1: &[OskKey] = &[
    key("F7", KeyAction::FunctionKey(7), 1),
    key("F8", KeyAction::FunctionKey(8), 1),
    key("F9", KeyAction::FunctionKey(9), 1),
    key("F10", KeyAction::FunctionKey(10), 1),
    key("F11", KeyAction::FunctionKey(11), 1),
    key("F12", KeyAction::FunctionKey(12), 1),
];
const FN_R2: &[OskKey] = &[
    key("ESC", KeyAction::Escape, 2),
    key("TAB", KeyAction::Tab, 2),
    key("HOME", KeyAction::Home, 1),
    key("END", KeyAction::End, 1),
    key("PGUP", KeyAction::PageUp, 1),
    key("PGDN", KeyAction::PageDown, 1),
];
const FN_R3: &[OskKey] = &[
    key("LEFT", KeyAction::Nav(NavDir::Left), 1),
    key("UP", KeyAction::Nav(NavDir::Up), 1),
    key("DOWN", KeyAction::Nav(NavDir::Down), 1),
    key("RIGHT", KeyAction::Nav(NavDir::Right), 1),
    key("DEL", KeyAction::Delete, 2),
    key("BKSP", KeyAction::Backspace, 2),
];
const FN_R4: &[OskKey] = &[
    key("ABC", KeyAction::SwitchPlane(OskPlane::Alpha), 2),
    key("LANG", KeyAction::CycleLang, 2),
    key("SPACE", KeyAction::Space, 3),
    key("123", KeyAction::SwitchPlane(OskPlane::NumPad), 1),
    key("ENTER", KeyAction::Enter, 2),
];

const fn text_key(label: &'static str) -> OskKey {
    OskKey {
        label,
        action: KeyAction::Text(label),
        span: 1,
    }
}

/// Curated 4x8 tofu-safe emoticon & BMP symbol grid for the OSK Emoji tab.
/// Every entry uses strictly ASCII or standard BMP symbols (codepoint <= U+FFFF)
/// so standard handheld fonts render zero tofu boxes.
pub(crate) const EMOJI_GRID: [[&str; 8]; 4] = [
    [":)", ":D", ";)", ":P", ":(", ":O", "<3", "XD"],
    ["^_^", ">_<", "T_T", "-_-", "o_O", "GG", "GL", "WP"],
    ["★", "☆", "♥", "♦", "♣", "♠", "♪", "♫"],
    ["✓", "✗", "→", "←", "↑", "↓", "•", "…"],
];

/// Extended accented character strip (`s_rgExtendedKeys` parity from SteamOS `virtualkeyboard.js`)
/// for long-pressing accented Latin base keys (`a`, `e`, `i`, `o`, `u`, `c`, `n`, `s`, `y`, `z`).
pub(crate) const fn extended_keys_for(base: char) -> Option<&'static [char]> {
    match base {
        'a' => Some(&['à', 'á', 'â', 'ã', 'ä', 'å', 'æ', 'ā']),
        'A' => Some(&['À', 'Á', 'Â', 'Ã', 'Ä', 'Å', 'Æ', 'Ā']),
        'e' => Some(&['è', 'é', 'ê', 'ë', 'ē', 'ę']),
        'E' => Some(&['È', 'É', 'Ê', 'Ë', 'Ē', 'Ę']),
        'i' => Some(&['ì', 'í', 'î', 'ï', 'ī', 'į']),
        'I' => Some(&['Ì', 'Í', 'Î', 'Ï', 'Ī', 'Į']),
        'o' => Some(&['ò', 'ó', 'ô', 'õ', 'ö', 'ø', 'œ', 'ō']),
        'O' => Some(&['Ò', 'Ó', 'Ô', 'Õ', 'Ö', 'Ø', 'Œ', 'Ō']),
        'u' => Some(&['ù', 'ú', 'û', 'ü', 'ū']),
        'U' => Some(&['Ù', 'Ú', 'Û', 'Ü', 'Ū']),
        'c' => Some(&['ç', 'ć', 'č']),
        'C' => Some(&['Ç', 'Ć', 'Č']),
        'n' => Some(&['ñ', 'ń']),
        'N' => Some(&['Ñ', 'Ń']),
        's' => Some(&['ß', 'ś', 'š']),
        'S' => Some(&['Ś', 'Š']),
        'y' => Some(&['ý', 'ÿ']),
        'Y' => Some(&['Ý', 'Ÿ']),
        'z' => Some(&['ź', 'ż', 'ž']),
        'Z' => Some(&['Ź', 'Ż', 'Ž']),
        _ => None,
    }
}

const EMOJI_R0: &[OskKey] = &[
    text_key(":)"), text_key(":D"), text_key(";)"), text_key(":P"),
    text_key(":("), text_key(":O"), text_key("<3"), text_key("XD"),
];
const EMOJI_R1: &[OskKey] = &[
    text_key("^_^"), text_key(">_<"), text_key("T_T"), text_key("-_-"),
    text_key("o_O"), text_key("GG"), text_key("GL"), text_key("WP"),
];
const EMOJI_R2: &[OskKey] = &[
    text_key("★"), text_key("☆"), text_key("♥"), text_key("♦"),
    text_key("♣"), text_key("♠"), text_key("♪"), text_key("♫"),
];
const EMOJI_R3: &[OskKey] = &[
    text_key("✓"), text_key("✗"), text_key("→"), text_key("←"),
    text_key("↑"), text_key("↓"), text_key("•"), text_key("…"),
];
const EMOJI_R4: &[OskKey] = &[
    key("ABC", KeyAction::SwitchPlane(OskPlane::Alpha), 2),
    key("SPACE", KeyAction::Space, 3),
    key("BKSP", KeyAction::Backspace, 1),
    key("ENTER", KeyAction::Enter, 2),
];

const GRID_EMOJI: &[&[OskKey]] = &[EMOJI_R0, EMOJI_R1, EMOJI_R2, EMOJI_R3, EMOJI_R4];

const GRID_FUNCTION_KEYS: &[&[OskKey]] = &[FN_R0, FN_R1, FN_R2, FN_R3, FN_R4];

/// Resolved static key grid for an `(OskPlane, OskLangMode)` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayoutGrid {
    rows: &'static [&'static [OskKey]],
}

impl LayoutGrid {
    /// Returns the static key grid for the given plane and language mode.
    pub(crate) const fn for_layout(plane: OskPlane, lang: OskLangMode) -> Self {
        let rows = match (plane, lang) {
            (OskPlane::Alpha, OskLangMode::RuJcuken) => GRID_RU_ALPHA,
            (OskPlane::Alpha, OskLangMode::EnQwerty | OskLangMode::ZhPinyin) => GRID_EN_ALPHA,
            (OskPlane::Shift, OskLangMode::RuJcuken) => GRID_RU_SHIFT,
            (OskPlane::Shift, OskLangMode::EnQwerty | OskLangMode::ZhPinyin) => GRID_EN_SHIFT,
            (OskPlane::Symbols, _) => GRID_SYMBOLS,
            (OskPlane::NumPad, _) => GRID_NUMPAD,
            (OskPlane::FunctionKeys, _) => GRID_FUNCTION_KEYS,
            (OskPlane::Emoji, _) => GRID_EMOJI,
        };
        Self { rows }
    }

    /// Returns all rows in this grid.
    pub(crate) const fn rows(self) -> &'static [&'static [OskKey]] {
        self.rows
    }

    /// Number of rows in this grid.
    pub(crate) const fn row_count(self) -> usize {
        self.rows.len()
    }

    /// Number of keys in `row`, or `0` if out of bounds.
    pub(crate) fn row_len(self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |r| r.len())
    }

    /// Looks up the key at `(row, col)`.
    pub(crate) fn key_at(self, row: usize, col: usize) -> Option<OskKey> {
        self.rows.get(row)?.get(col).copied()
    }

    /// Clamps `(row, col)` to valid indices inside this grid.
    pub(crate) fn clamp_pos(self, row: usize, col: usize) -> (usize, usize) {
        if self.rows.is_empty() {
            return (0, 0);
        }
        let r = row.min(self.rows.len() - 1);
        let row_len = self.rows[r].len();
        let c = if row_len == 0 { 0 } else { col.min(row_len - 1) };
        (r, c)
    }

    /// Moves focus from `(row, col)` in `dir` using the default Steam Deck
    /// policy (horizontal wrap, vertical clamp) with deterministic horizontal
    /// center-projection across variable-width rows (Space, Shift, Enter, etc.).
    pub(crate) fn move_focus(self, row: usize, col: usize, dir: NavDir) -> (usize, usize) {
        self.move_focus_with_policy(row, col, dir, NavPolicy::STEAM_DECK)
    }

    /// Moves focus from `(row, col)` in `dir` using explicit wrap/clamp rules.
    pub(crate) fn move_focus_with_policy(
        self,
        row: usize,
        col: usize,
        dir: NavDir,
        policy: NavPolicy,
    ) -> (usize, usize) {
        if self.rows.is_empty() {
            return (0, 0);
        }
        let (r, c) = self.clamp_pos(row, col);
        let cur_row = self.rows[r];
        if cur_row.is_empty() {
            return (r, 0);
        }

        match dir {
            NavDir::Left => {
                let next_c = if c > 0 {
                    c - 1
                } else {
                    match policy.horizontal {
                        EdgeBehavior::Wrap => cur_row.len() - 1,
                        EdgeBehavior::Clamp => 0,
                    }
                };
                (r, next_c)
            }
            NavDir::Right => {
                let next_c = if c + 1 < cur_row.len() {
                    c + 1
                } else {
                    match policy.horizontal {
                        EdgeBehavior::Wrap => 0,
                        EdgeBehavior::Clamp => cur_row.len() - 1,
                    }
                };
                (r, next_c)
            }
            NavDir::Up => {
                let next_r = if r > 0 {
                    r - 1
                } else {
                    match policy.vertical {
                        EdgeBehavior::Wrap => self.rows.len() - 1,
                        EdgeBehavior::Clamp => return (r, c),
                    }
                };
                let next_c = project_column(cur_row, c, self.rows[next_r]);
                (next_r, next_c)
            }
            NavDir::Down => {
                let next_r = if r + 1 < self.rows.len() {
                    r + 1
                } else {
                    match policy.vertical {
                        EdgeBehavior::Wrap => 0,
                        EdgeBehavior::Clamp => return (r, c),
                    }
                };
                let next_c = project_column(cur_row, c, self.rows[next_r]);
                (next_r, next_c)
            }
        }
    }
}

/// Projects the visual horizontal center of `cur_row[cur_col]` onto `target_row`
/// using exact integer arithmetic (no floating-point nondeterminism).
///
/// Selection priority:
/// 1. Keys whose normalized horizontal span contains the source key's center.
/// 2. Smallest distance between normalized key centers.
/// 3. Lowest column index (deterministic tie-break).
fn project_column(cur_row: &[OskKey], cur_col: usize, target_row: &[OskKey]) -> usize {
    if target_row.is_empty() {
        return 0;
    }

    let mut cur_w: u64 = 0;
    let mut cur_start: u64 = 0;
    let mut cur_span: u64 = 1;
    for (idx, k) in cur_row.iter().enumerate() {
        let span = u64::from(k.span.max(1));
        if idx == cur_col {
            cur_start = cur_w;
            cur_span = span;
        }
        cur_w += span;
    }
    if cur_w == 0 {
        return 0;
    }

    let tgt_w: u64 = target_row.iter().map(|k| u64::from(k.span.max(1))).sum();
    if tgt_w == 0 {
        return 0;
    }

    // Source center normalized to [0, 2 * cur_w * tgt_w]:
    // (cur_start + cur_span / 2) / cur_w * (2 * cur_w * tgt_w)
    //   = (2 * cur_start + cur_span) * tgt_w
    let cur_scaled = (2 * cur_start + cur_span) * tgt_w;

    let mut best_col = 0usize;
    let mut best_contains = false;
    let mut best_dist = u64::MAX;

    let mut tgt_start: u64 = 0;
    for (idx, k) in target_row.iter().enumerate() {
        let span = u64::from(k.span.max(1));
        let tgt_end = tgt_start + span;

        let low = 2 * tgt_start * cur_w;
        let high = 2 * tgt_end * cur_w;
        let contains = cur_scaled >= low && cur_scaled <= high;

        let tgt_scaled = (2 * tgt_start + span) * cur_w;
        let dist = cur_scaled.abs_diff(tgt_scaled);

        let better = match (contains, best_contains) {
            (true, false) => true,
            (false, true) => false,
            _ => dist < best_dist,
        };
        if better {
            best_col = idx;
            best_contains = contains;
            best_dist = dist;
        }

        tgt_start = tgt_end;
    }

    best_col
}

/// Pure signal indicating whether an OSK layout/plane/sensitivity transition
/// must clear any in-progress Pinyin preedit buffer.
///
/// Rules:
/// - Sensitive fields (`sensitive_field == true`) unconditionally require
///   clearing preedit (`C08.12-14`), preventing any Pinyin state from persisting
///   into a password/PIN field.
/// - Any language mode change (`prev_lang != next_lang`) requires clearing
///   preedit so partial syllables never leak across language modes.
/// - Any layout plane change (`prev_plane != next_plane`) requires clearing
///   preedit so shifting or switching to `Symbols`/`NumPad`/`FunctionKeys`
///   never leaves stale Pinyin composition active.
/// - A no-op transition on a non-sensitive field preserves active composition.
pub(crate) const fn should_clear_preedit_on_switch(
    prev_plane: OskPlane,
    prev_lang: OskLangMode,
    next_plane: OskPlane,
    next_lang: OskLangMode,
    sensitive_field: bool,
) -> bool {
    sensitive_field || prev_plane as u8 != next_plane as u8 || prev_lang as u8 != next_lang as u8
}

/// Outcome of a stateful layout or language transition on `OskLayoutState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayoutSwitchResult {
    /// Whether the effective `(plane, lang)` changed.
    pub(crate) changed: bool,
    /// Whether the caller must clear any active Pinyin preedit buffer.
    pub(crate) clear_preedit: bool,
}

/// Stateful controller for Steam Deck Game Mode OSK plane, language mode,
/// sensitive-field enforcement, and grid focus position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OskLayoutState {
    plane: OskPlane,
    lang: OskLangMode,
    sensitive_field: bool,
    focus: (usize, usize),
}

impl Default for OskLayoutState {
    fn default() -> Self {
        Self {
            plane: OskPlane::Alpha,
            lang: OskLangMode::EnQwerty,
            sensitive_field: false,
            focus: (0, 0),
        }
    }
}

impl OskLayoutState {
    /// Creates a new layout state, enforcing sensitive-field rules immediately.
    pub(crate) fn new(lang: OskLangMode, sensitive_field: bool) -> Self {
        Self {
            plane: OskPlane::Alpha,
            lang: lang.sanitize(sensitive_field),
            sensitive_field,
            focus: (0, 0),
        }
    }

    pub(crate) const fn plane(&self) -> OskPlane {
        self.plane
    }

    pub(crate) const fn lang(&self) -> OskLangMode {
        self.lang
    }

    pub(crate) const fn sensitive_field(&self) -> bool {
        self.sensitive_field
    }

    pub(crate) const fn focus(&self) -> (usize, usize) {
        self.focus
    }

    /// Returns the active key grid for the current plane and language mode.
    pub(crate) const fn grid(&self) -> LayoutGrid {
        LayoutGrid::for_layout(self.plane, self.lang)
    }

    /// Updates whether the focused input field is sensitive (password / PIN).
    ///
    /// Entering a sensitive field unconditionally blocks `ZhPinyin` (falling
    /// back to `EnQwerty`) and signals `clear_preedit = true`.
    pub(crate) fn set_sensitive_field(&mut self, sensitive: bool) -> LayoutSwitchResult {
        let prev_plane = self.plane;
        let prev_lang = self.lang;
        self.sensitive_field = sensitive;
        self.lang = self.lang.sanitize(sensitive);
        self.focus = self.grid().clamp_pos(self.focus.0, self.focus.1);
        LayoutSwitchResult {
            changed: self.lang != prev_lang,
            clear_preedit: should_clear_preedit_on_switch(
                prev_plane,
                prev_lang,
                self.plane,
                self.lang,
                sensitive,
            ),
        }
    }

    /// Attempts to switch to `next_lang`.
    ///
    /// If `sensitive_field == true` and `next_lang == OskLangMode::ZhPinyin`,
    /// the request is blocked (current safe language is preserved, or coerced
    /// to `EnQwerty`) and `clear_preedit` is reported `true`.
    pub(crate) fn set_lang(&mut self, next_lang: OskLangMode) -> LayoutSwitchResult {
        let prev_plane = self.plane;
        let prev_lang = self.lang;
        let target_lang = if next_lang.is_allowed(self.sensitive_field) {
            next_lang
        } else {
            prev_lang.sanitize(self.sensitive_field)
        };
        self.lang = target_lang;
        self.focus = self.grid().clamp_pos(self.focus.0, self.focus.1);
        LayoutSwitchResult {
            changed: self.lang != prev_lang,
            clear_preedit: should_clear_preedit_on_switch(
                prev_plane,
                prev_lang,
                self.plane,
                self.lang,
                self.sensitive_field,
            ),
        }
    }

    /// Cycles to the next permitted language mode.
    pub(crate) fn cycle_lang(&mut self) -> LayoutSwitchResult {
        let next = self.lang.next(self.sensitive_field);
        self.set_lang(next)
    }

    /// Switches to `next_plane`, clamping focus to the new grid bounds.
    pub(crate) fn set_plane(&mut self, next_plane: OskPlane) -> LayoutSwitchResult {
        let prev_plane = self.plane;
        let prev_lang = self.lang;
        self.plane = next_plane;
        self.focus = self.grid().clamp_pos(self.focus.0, self.focus.1);
        LayoutSwitchResult {
            changed: self.plane != prev_plane,
            clear_preedit: should_clear_preedit_on_switch(
                prev_plane,
                prev_lang,
                self.plane,
                self.lang,
                self.sensitive_field,
            ),
        }
    }

    /// Toggles between `Alpha` and `Shift` planes.
    pub(crate) fn toggle_shift(&mut self) -> LayoutSwitchResult {
        let next = match self.plane {
            OskPlane::Shift => OskPlane::Alpha,
            _ => OskPlane::Shift,
        };
        self.set_plane(next)
    }

    /// Moves focus one step in `dir` on the active grid.
    pub(crate) fn move_focus(&mut self, dir: NavDir) -> (usize, usize) {
        self.focus = self.grid().move_focus(self.focus.0, self.focus.1, dir);
        self.focus
    }

    /// Moves focus one step in `dir` on the active grid using `policy`.
    pub(crate) fn move_focus_with_policy(
        &mut self,
        dir: NavDir,
        policy: NavPolicy,
    ) -> (usize, usize) {
        self.focus =
            self.grid()
                .move_focus_with_policy(self.focus.0, self.focus.1, dir, policy);
        self.focus
    }

    /// Sets the focus position directly, clamping to active grid bounds.
    pub(crate) fn set_focus(&mut self, row: usize, col: usize) -> (usize, usize) {
        self.focus = self.grid().clamp_pos(row, col);
        self.focus
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_five_planes_have_valid_non_empty_grids_for_all_languages() {
        for plane in OskPlane::ALL {
            assert!(!plane.badge().is_empty());
            for lang in OskLangMode::ALL {
                let grid = LayoutGrid::for_layout(plane, lang);
                assert!(
                    grid.row_count() >= 5,
                    "plane {plane:?} / {lang:?} should have 5 rows"
                );
                for (r_idx, row) in grid.rows().iter().enumerate() {
                    assert!(
                        !row.is_empty(),
                        "plane {plane:?} / {lang:?} row {r_idx} must be non-empty"
                    );
                    for k in *row {
                        assert!(!k.label.is_empty());
                        assert!(k.span >= 1);
                    }
                }
            }
        }

        // Verify distinct plane contents across all 5 planes.
        let alpha = LayoutGrid::for_layout(OskPlane::Alpha, OskLangMode::EnQwerty);
        let shift = LayoutGrid::for_layout(OskPlane::Shift, OskLangMode::EnQwerty);
        let sym = LayoutGrid::for_layout(OskPlane::Symbols, OskLangMode::EnQwerty);
        let num = LayoutGrid::for_layout(OskPlane::NumPad, OskLangMode::EnQwerty);
        let fkeys = LayoutGrid::for_layout(OskPlane::FunctionKeys, OskLangMode::EnQwerty);

        assert_eq!(alpha.key_at(1, 0).map(|k| k.action), Some(KeyAction::Char('q')));
        assert_eq!(shift.key_at(1, 0).map(|k| k.action), Some(KeyAction::Char('Q')));
        assert_eq!(sym.key_at(0, 0).map(|k| k.action), Some(KeyAction::Char('!')));
        assert_eq!(num.key_at(0, 0).map(|k| k.action), Some(KeyAction::Char('7')));
        assert_eq!(fkeys.key_at(0, 0).map(|k| k.action), Some(KeyAction::FunctionKey(1)));
        assert_eq!(fkeys.key_at(1, 5).map(|k| k.action), Some(KeyAction::FunctionKey(12)));

        // Russian JCUKEN differs from QWERTY on Alpha & Shift planes.
        let ru_alpha = LayoutGrid::for_layout(OskPlane::Alpha, OskLangMode::RuJcuken);
        let ru_shift = LayoutGrid::for_layout(OskPlane::Shift, OskLangMode::RuJcuken);
        assert_eq!(ru_alpha.key_at(1, 0).map(|k| k.action), Some(KeyAction::Char('й')));
        assert_eq!(ru_shift.key_at(1, 0).map(|k| k.action), Some(KeyAction::Char('Й')));
    }

    #[test]
    fn sensitive_field_blocks_zh_pinyin_unconditionally_and_restricts_cycle() {
        // Direct mode guards (C08.12-14).
        assert!(!OskLangMode::ZhPinyin.is_allowed(true));
        assert!(OskLangMode::EnQwerty.is_allowed(true));
        assert!(OskLangMode::RuJcuken.is_allowed(true));
        assert!(OskLangMode::ZhPinyin.is_allowed(false));

        assert_eq!(OskLangMode::ZhPinyin.sanitize(true), OskLangMode::EnQwerty);
        assert_eq!(OskLangMode::EnQwerty.sanitize(true), OskLangMode::EnQwerty);
        assert_eq!(OskLangMode::RuJcuken.sanitize(true), OskLangMode::RuJcuken);

        // Non-sensitive cycling visits all 3 modes.
        let mut mode = OskLangMode::ZhPinyin;
        mode = mode.next(false);
        assert_eq!(mode, OskLangMode::EnQwerty);
        mode = mode.next(false);
        assert_eq!(mode, OskLangMode::RuJcuken);
        mode = mode.next(false);
        assert_eq!(mode, OskLangMode::ZhPinyin);

        // Sensitive cycling strictly alternates EnQwerty <-> RuJcuken.
        assert_eq!(OskLangMode::ZhPinyin.next(true), OskLangMode::EnQwerty);
        assert_eq!(OskLangMode::ZhPinyin.prev(true), OskLangMode::EnQwerty);
        let mut s_mode = OskLangMode::EnQwerty;
        for _ in 0..6 {
            s_mode = s_mode.next(true);
            assert_ne!(s_mode, OskLangMode::ZhPinyin);
        }
        assert_eq!(OskLangMode::EnQwerty.next(true), OskLangMode::RuJcuken);
        assert_eq!(OskLangMode::RuJcuken.next(true), OskLangMode::EnQwerty);
        assert_eq!(OskLangMode::EnQwerty.prev(true), OskLangMode::RuJcuken);
        assert_eq!(OskLangMode::RuJcuken.prev(true), OskLangMode::EnQwerty);

        // Stateful controller: constructing with ZhPinyin + sensitive coerces to EnQwerty.
        let mut state = OskLayoutState::new(OskLangMode::ZhPinyin, true);
        assert_eq!(state.lang(), OskLangMode::EnQwerty);

        // Direct set_lang(ZhPinyin) while sensitive is blocked.
        let res = state.set_lang(OskLangMode::ZhPinyin);
        assert_eq!(state.lang(), OskLangMode::EnQwerty);
        assert!(!res.changed);
        assert!(res.clear_preedit);

        // Cycling while sensitive switches EnQwerty -> RuJcuken -> EnQwerty.
        assert!(state.cycle_lang().changed);
        assert_eq!(state.lang(), OskLangMode::RuJcuken);
        // Attempting ZhPinyin from RuJcuken while sensitive preserves RuJcuken.
        let blocked = state.set_lang(OskLangMode::ZhPinyin);
        assert_eq!(state.lang(), OskLangMode::RuJcuken);
        assert!(!blocked.changed);
        assert!(blocked.clear_preedit);

        assert!(state.cycle_lang().changed);
        assert_eq!(state.lang(), OskLangMode::EnQwerty);

        // Entering sensitive field from active ZhPinyin immediately drops Pinyin and clears preedit.
        let mut normal = OskLayoutState::new(OskLangMode::ZhPinyin, false);
        assert_eq!(normal.lang(), OskLangMode::ZhPinyin);
        let switched = normal.set_sensitive_field(true);
        assert_eq!(normal.lang(), OskLangMode::EnQwerty);
        assert!(switched.changed);
        assert!(switched.clear_preedit);
    }

    #[test]
    fn grid_navigation_wraps_horizontally_and_clamps_vertically_by_default() {
        let grid = LayoutGrid::for_layout(OskPlane::Alpha, OskLangMode::EnQwerty);

        // Horizontal wrap on row 0 (10 keys).
        assert_eq!(grid.move_focus(0, 0, NavDir::Left), (0, 9));
        assert_eq!(grid.move_focus(0, 9, NavDir::Right), (0, 0));

        // Horizontal wrap on shorter bottom row (6 keys).
        assert_eq!(grid.move_focus(4, 0, NavDir::Left), (4, 5));
        assert_eq!(grid.move_focus(4, 5, NavDir::Right), (4, 0));

        // Vertical clamp at top and bottom rows.
        assert_eq!(grid.move_focus(0, 3, NavDir::Up), (0, 3));
        assert_eq!(grid.move_focus(4, 2, NavDir::Down), (4, 2));

        // Explicit policy overrides: CLAMP_ALL clamps horizontally; WRAP_ALL wraps vertically.
        assert_eq!(
            grid.move_focus_with_policy(0, 0, NavDir::Left, NavPolicy::CLAMP_ALL),
            (0, 0)
        );
        assert_eq!(
            grid.move_focus_with_policy(0, 9, NavDir::Right, NavPolicy::CLAMP_ALL),
            (0, 9)
        );
        let wrapped_up = grid.move_focus_with_policy(0, 0, NavDir::Up, NavPolicy::WRAP_ALL);
        assert_eq!(wrapped_up.0, 4);
        assert_eq!(grid.key_at(wrapped_up.0, wrapped_up.1).map(|k| k.label), Some("#+="));

        // Out-of-bounds input coordinates never panic and are clamped safely.
        let safe = grid.move_focus(99, 99, NavDir::Right);
        assert_eq!(safe, (4, 0));
    }

    #[test]
    fn grid_navigation_projects_accurately_across_uneven_variable_width_rows() {
        let grid = LayoutGrid::for_layout(OskPlane::Alpha, OskLangMode::EnQwerty);

        // Row 3 has: Shift(2), z, x, c, v, b, n, m, '.', Bksp(2) -> 10 keys, 12 units.
        // Row 4 has: #+=(2), LANG(2), SPACE(4), 123(1), Fn(1), ENTER(2) -> 6 keys, 12 units.
        // Moving Down from 'c' (col 3, span [4,5)/12) must land on SPACE (col 2, span [4,8)/12),
        // not LANG (span [2,4)/12), because SPACE directly contains 'c's center.
        let down_from_c = grid.move_focus(3, 3, NavDir::Down);
        assert_eq!(down_from_c, (4, 2));
        assert_eq!(grid.key_at(down_from_c.0, down_from_c.1).map(|k| k.action), Some(KeyAction::Space));

        // Moving Down from 'n' (col 6, span [7,8)/12) also lands on SPACE.
        let down_from_n = grid.move_focus(3, 6, NavDir::Down);
        assert_eq!(down_from_n, (4, 2));

        // Moving Down from 'm' (col 7, span [8,9)/12) lands on '123' (col 3, span [8,9)/12).
        let down_from_m = grid.move_focus(3, 7, NavDir::Down);
        assert_eq!(down_from_m, (4, 3));
        assert_eq!(
            grid.key_at(down_from_m.0, down_from_m.1).map(|k| k.action),
            Some(KeyAction::SwitchPlane(OskPlane::NumPad))
        );

        // Moving Down from Shift (col 0, span [0,2)/12) lands on #+= (col 0, span [0,2)/12).
        assert_eq!(grid.move_focus(3, 0, NavDir::Down), (4, 0));

        // Moving Down from Bksp (col 9, span [10,12)/12) lands on ENTER (col 5, span [10,12)/12).
        let down_from_bksp = grid.move_focus(3, 9, NavDir::Down);
        assert_eq!(down_from_bksp, (4, 5));
        assert_eq!(
            grid.key_at(down_from_bksp.0, down_from_bksp.1).map(|k| k.action),
            Some(KeyAction::Enter)
        );

        // Moving Up from SPACE (center 6/12) lands deterministically on 'v' (col 4, tie-break with 'b').
        let up_from_space = grid.move_focus(4, 2, NavDir::Up);
        assert_eq!(up_from_space, (3, 4));
        assert_eq!(grid.key_at(up_from_space.0, up_from_space.1).map(|k| k.action), Some(KeyAction::Char('v')));

        // NumPad uneven rows: Row 2 has [1, 2, 3, +] (4 units); Row 3 has [0(2), ., ENTER(2)] (5 units).
        let num = LayoutGrid::for_layout(OskPlane::NumPad, OskLangMode::EnQwerty);
        let down_from_1 = num.move_focus(2, 0, NavDir::Down);
        assert_eq!(down_from_1, (3, 0));
        assert_eq!(num.key_at(down_from_1.0, down_from_1.1).map(|k| k.action), Some(KeyAction::Char('0')));
        let down_from_plus = num.move_focus(2, 3, NavDir::Down);
        assert_eq!(down_from_plus, (3, 2));
        assert_eq!(num.key_at(down_from_plus.0, down_from_plus.1).map(|k| k.action), Some(KeyAction::Enter));

        // FunctionKeys uneven rows: Row 2 has [ESC(2), TAB(2), HOME, END, PGUP, PGDN] (8 units);
        // Row 1 has [F7..F12] (6 units).
        let fkeys = LayoutGrid::for_layout(OskPlane::FunctionKeys, OskLangMode::EnQwerty);
        let up_from_esc = fkeys.move_focus(2, 0, NavDir::Up);
        assert_eq!(up_from_esc, (1, 0)); // F7
        let up_from_pgdn = fkeys.move_focus(2, 5, NavDir::Up);
        assert_eq!(up_from_pgdn, (1, 5)); // F12
    }

    #[test]
    fn layout_switch_preedit_reset_signal_is_clean_and_exact() {
        // No-op transition on non-sensitive field preserves active composition.
        assert!(!should_clear_preedit_on_switch(
            OskPlane::Alpha,
            OskLangMode::ZhPinyin,
            OskPlane::Alpha,
            OskLangMode::ZhPinyin,
            false,
        ));
        assert!(!should_clear_preedit_on_switch(
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            false,
        ));

        // Sensitive field always signals preedit clear even on no-op.
        assert!(should_clear_preedit_on_switch(
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            true,
        ));

        // Language switch always clears preedit.
        assert!(should_clear_preedit_on_switch(
            OskPlane::Alpha,
            OskLangMode::ZhPinyin,
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            false,
        ));
        assert!(should_clear_preedit_on_switch(
            OskPlane::Alpha,
            OskLangMode::EnQwerty,
            OskPlane::Alpha,
            OskLangMode::ZhPinyin,
            false,
        ));

        // Plane switch from Alpha to any other plane clears preedit.
        for next_plane in [
            OskPlane::Shift,
            OskPlane::Symbols,
            OskPlane::NumPad,
            OskPlane::FunctionKeys,
            OskPlane::Emoji,
        ] {
            assert!(should_clear_preedit_on_switch(
                OskPlane::Alpha,
                OskLangMode::ZhPinyin,
                next_plane,
                OskLangMode::ZhPinyin,
                false,
            ));
        }

        // Stateful controller mirrors the same reset signal on plane and language transitions.
        let mut state = OskLayoutState::new(OskLangMode::ZhPinyin, false);
        assert!(!state.set_plane(OskPlane::Alpha).clear_preedit);
        assert!(state.toggle_shift().clear_preedit);
        assert_eq!(state.plane(), OskPlane::Shift);
        assert!(state.set_plane(OskPlane::NumPad).clear_preedit);
        assert_eq!(state.plane(), OskPlane::NumPad);
        assert!(state.cycle_lang().clear_preedit);
        assert_eq!(state.lang(), OskLangMode::EnQwerty);
    }

    #[test]
    fn extended_keys_lookup_covers_all_accented_bases_and_rejects_others() {
        let bases = [
            'a', 'A', 'e', 'E', 'i', 'I', 'o', 'O', 'u', 'U',
            'c', 'C', 'n', 'N', 's', 'S', 'y', 'Y', 'z', 'Z',
        ];
        for base in bases {
            let variants = extended_keys_for(base)
                .unwrap_or_else(|| panic!("missing extended keys for '{base}'"));
            assert!(!variants.is_empty(), "empty variants for '{base}'");
            for (idx, &ch) in variants.iter().enumerate() {
                assert!(!ch.is_control());
                assert!(
                    !variants[..idx].contains(&ch),
                    "duplicate extended key '{ch}' for '{base}'"
                );
            }
        }
        // Sample expected accented characters.
        assert!(extended_keys_for('a').unwrap().contains(&'á'));
        assert!(extended_keys_for('E').unwrap().contains(&'É'));
        assert!(extended_keys_for('n').unwrap().contains(&'ñ'));
        assert!(extended_keys_for('c').unwrap().contains(&'ç'));
        assert!(extended_keys_for('s').unwrap().contains(&'ß'));
        assert!(extended_keys_for('u').unwrap().contains(&'ü'));

        // Digits and non-accented consonants have no extended-key strip.
        for non_accented in ['1', '0', 'q', 'w', 'r', 't', 'p', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'x', 'v', 'b', 'm'] {
            assert_eq!(extended_keys_for(non_accented), None);
        }
    }

    #[test]
    fn emoji_grid_bounds_and_tofu_safety() {
        assert_eq!(EMOJI_GRID.len(), 4);
        for row in &EMOJI_GRID {
            assert_eq!(row.len(), 8);
            for item in row {
                assert!(!item.is_empty());
                for ch in item.chars() {
                    assert!(!ch.is_control());
                    assert!(
                        (ch as u32) <= 0xFFFF,
                        "Emoji grid entry {item:?} contains non-BMP codepoint U+{:X}",
                        ch as u32
                    );
                }
            }
        }
        let emoji_plane = LayoutGrid::for_layout(OskPlane::Emoji, OskLangMode::EnQwerty);
        assert_eq!(emoji_plane.row_count(), 5);
        assert_eq!(emoji_plane.key_at(0, 0).map(|k| k.action), Some(KeyAction::Text(":)")));
        assert_eq!(emoji_plane.key_at(2, 0).map(|k| k.action), Some(KeyAction::Text("★")));
        assert_eq!(
            emoji_plane.key_at(4, 0).map(|k| k.action),
            Some(KeyAction::SwitchPlane(OskPlane::Alpha))
        );
    }
}
