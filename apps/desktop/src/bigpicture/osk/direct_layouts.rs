//! Native direct alphabetic keymaps. This compact virtual ANSI-sized matrix
//! retains the existing OSK hit geometry; the locale-specific ISO extra key,
//! currency and bracket characters are also available through the symbol page.
//! Accent/dead-key faces emit their literal characters; extended-letter menus
//! supply combining-language letters without claiming an external IME backend.
use super::{OskInputLanguage, first_char, key_legends};

type Pair = (&'static str, &'static str);

pub(super) struct Matrix {
    pub(super) row0: [Pair; 13],
    pub(super) row1: [(&'static str, &'static str, f32); 13],
    pub(super) row2: [Pair; 11],
    pub(super) row3: [Pair; 10],
}

const fn weighted(row: [Pair; 13]) -> [(&'static str, &'static str, f32); 13] {
    let mut out = [("", "", 1.0); 13];
    let mut i = 0;
    while i < row.len() {
        out[i] = (row[i].0, row[i].1, if i == 12 { 1.7 } else { 1.0 });
        i += 1;
    }
    out
}

const DE: Matrix = Matrix {
    row0: [("^", "°"), ("1", "!"), ("2", "\""), ("3", "§"), ("4", "$"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("ß", "?"), ("´", "`")],
    row1: weighted([("q", "Q"), ("w", "W"), ("e", "E"), ("r", "R"), ("t", "T"),
        ("z", "Z"), ("u", "U"), ("i", "I"), ("o", "O"), ("p", "P"), ("ü", "Ü"), ("+", "*"), ("#", "'")]),
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("ö", "Ö"), ("ä", "Ä")],
    row3: [("y", "Y"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
        ("n", "N"), ("m", "M"), (",", ";"), (".", ":"), ("-", "_")],
};

const FR: Matrix = Matrix {
    row0: [("²", "~"), ("&", "1"), ("é", "2"), ("\"", "3"), ("'", "4"), ("(", "5"),
        ("-", "6"), ("è", "7"), ("_", "8"), ("ç", "9"), ("à", "0"), (")", "°"), ("=", "+")],
    row1: weighted([("a", "A"), ("z", "Z"), ("e", "E"), ("r", "R"), ("t", "T"),
        ("y", "Y"), ("u", "U"), ("i", "I"), ("o", "O"), ("p", "P"), ("^", "¨"), ("$", "£"), ("*", "µ")]),
    row2: [("q", "Q"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("m", "M"), ("ù", "%")],
    row3: [("w", "W"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"), ("n", "N"),
        (",", "?"), (";", "."), (":", "/"), ("!", "§")],
};

const ES: Matrix = Matrix {
    row0: [("º", "ª"), ("1", "!"), ("2", "\""), ("3", "·"), ("4", "$"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("'", "?"), ("¡", "¿")],
    row1: weighted([("q", "Q"), ("w", "W"), ("e", "E"), ("r", "R"), ("t", "T"),
        ("y", "Y"), ("u", "U"), ("i", "I"), ("o", "O"), ("p", "P"), ("`", "^"), ("+", "*"), ("ç", "Ç")]),
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("ñ", "Ñ"), ("´", "¨")],
    row3: [("z", "Z"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
        ("n", "N"), ("m", "M"), (",", ";"), (".", ":"), ("-", "_")],
};


// Public Nordic QWERTY conventions projected into the existing virtual
// matrix. The Danish/Norwegian home-row orders are intentionally different;
// Swedish and Finnish share faces, not their persisted layout identity.
const NORDIC_Q: [(&str, &str, f32); 13] = weighted([
    ("q", "Q"), ("w", "W"), ("e", "E"), ("r", "R"), ("t", "T"),
    ("y", "Y"), ("u", "U"), ("i", "I"), ("o", "O"), ("p", "P"),
    ("å", "Å"), ("¨", "^"), ("'", "*"),
]);
const NORDIC_Z: [Pair; 10] = [
    ("z", "Z"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
    ("n", "N"), ("m", "M"), (",", ";"), (".", ":"), ("-", "_"),
];
const DK: Matrix = Matrix {
    row0: [("½", "§"), ("1", "!"), ("2", "\""), ("3", "#"), ("4", "¤"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("+", "?"), ("´", "`")],
    row1: NORDIC_Q,
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("æ", "Æ"), ("ø", "Ø")],
    row3: NORDIC_Z,
};
const NO: Matrix = Matrix {
    row0: [("|", "§"), ("1", "!"), ("2", "\""), ("3", "#"), ("4", "¤"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("+", "?"), ("\\", "`")],
    row1: NORDIC_Q,
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("ø", "Ø"), ("æ", "Æ")],
    row3: NORDIC_Z,
};
const SE_FI: Matrix = Matrix {
    row0: [("§", "½"), ("1", "!"), ("2", "\""), ("3", "#"), ("4", "¤"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("+", "?"), ("´", "`")],
    row1: NORDIC_Q,
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("ö", "Ö"), ("ä", "Ä")],
    row3: NORDIC_Z,
};

// Keep the 3×8 symbol panel and its ten digit positions. The remaining
// cells cover every ASCII punctuation character absent from any of these
// layouts, plus the two common European currency symbols. Both native surfaces
// expose this same set; no unsupported dead-key or IME capability is implied.
pub(super) const SYMBOLS: [[char; 8]; 3] = [
    ['7', '8', '9', '0', '<', '>', '[', ']'],
    ['4', '5', '6', '{', '}', '\\', '|', '@'],
    ['1', '2', '3', '#', '~', '`', '€', '£'],
];


// Nordic Shift+4 emits ¤; keep $ reachable without changing the older
// layouts or the shared 24-cell surface.
const NORDIC_SYMBOLS: [[char; 8]; 3] = [
    ['7', '8', '9', '0', '<', '>', '[', ']'],
    ['4', '5', '6', '{', '}', '\\', '|', '@'],
    ['1', '2', '3', '$', '~', '`', '€', '£'],
];

pub(super) fn symbols(lang: OskInputLanguage) -> &'static [[char; 8]; 3] {
    match lang {
        OskInputLanguage::DaDkQwerty | OskInputLanguage::NbNoQwerty
        | OskInputLanguage::SvSeQwerty | OskInputLanguage::FiFiQwerty => &NORDIC_SYMBOLS,
        _ => &SYMBOLS,
    }
}

pub(super) fn compact_symbols(lang: OskInputLanguage) -> [String; 4] {
    let chars: Vec<_> = symbols(lang).iter().flatten().copied().collect();
    std::array::from_fn(|i| chars[i * 6..(i + 1) * 6].iter().collect())
}

pub(super) fn matrix(lang: OskInputLanguage) -> Option<&'static Matrix> {
    match lang {
        OskInputLanguage::DeDeQwertz => Some(&DE),
        OskInputLanguage::FrFrAzerty => Some(&FR),
        OskInputLanguage::EsEsQwerty => Some(&ES),
        OskInputLanguage::DaDkQwerty => Some(&DK),
        OskInputLanguage::NbNoQwerty => Some(&NO),
        OskInputLanguage::SvSeQwerty | OskInputLanguage::FiFiQwerty => Some(&SE_FI),
        _ => None,
    }
}

/// Shifted digits/punctuation remain accessible regardless of Caps Lock;
/// Caps on the special direct accented faces provides the uppercase letter.
pub(super) fn legends(base: &'static str, shifted: &'static str, shift: bool, caps: bool) -> Pair {
    let upper = match base {
        "é" => Some("É"), "è" => Some("È"), "ç" if shifted == "9" => Some("Ç"),
        "à" => Some("À"), "ù" => Some("Ù"), "ß" => Some("ẞ"),
        // Ordinal indicators are symbols, not a case pair.
        "º" => return if shift { (shifted, base) } else { (base, shifted) },
        _ => None,
    };
    if let Some(upper) = upper {
        return if shift { (shifted, if caps { upper } else { base }) }
            else if caps { (upper, shifted) } else { (base, shifted) };
    }
    key_legends(base, shifted, shift, caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use OskInputLanguage::*;

    #[test]
    fn w52_native_direct_matrix_dimensions_cases_and_symbols() {
        for lang in [DeDeQwertz, FrFrAzerty, EsEsQwerty, DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty] {
            let matrix = matrix(lang).unwrap();
            for (shift, caps) in [(false, false), (true, false), (false, true), (true, true)] {
                let rows = matrix.compact_rows(shift, caps);
                assert_eq!(rows.each_ref().map(|row| row.chars().count()), [13, 13, 11, 10]);
                assert!(rows.iter().flat_map(|row| row.chars()).all(|ch| !ch.is_control()));
            }
            let base = matrix.compact_rows(false, false).concat();
            assert!(('a'..='z').all(|ch| base.contains(ch)), "{lang:?}");
            let shifted = matrix.compact_rows(true, false).concat();
            assert!(('0'..='9').all(|ch| base.contains(ch) || shifted.contains(ch)), "{lang:?}");
            let rendered = compact_symbols(lang).concat();
            assert_eq!(rendered.chars().count(), 24);
            assert!(symbols(lang).iter().flatten().all(|&ch| rendered.contains(ch)));
            assert!(('!'..='~').filter(|ch| ch.is_ascii_punctuation())
                .all(|ch| base.contains(ch) || shifted.contains(ch) || rendered.contains(ch)), "{lang:?}");
        }
        assert_eq!(matrix(DeDeQwertz).unwrap().compact_rows(false, false)[1], "qwertzuiopü+#");
        assert_eq!(matrix(FrFrAzerty).unwrap().compact_rows(false, false)[1], "azertyuiop^$*");
        assert_eq!(matrix(EsEsQwerty).unwrap().compact_rows(false, false)[2], "asdfghjklñ´");
        assert_eq!(legends("é", "2", true, true).0, "2");
        assert_eq!(legends("é", "2", false, true).0, "É");
        assert_eq!(legends("ñ", "Ñ", false, true).0, "Ñ");
        assert_eq!(legends("ñ", "Ñ", true, true).0, "ñ");
        assert_eq!(legends("ß", "?", false, true).0, "ẞ");
    }

    #[test]
    fn w52_nordic_direct_rows_have_native_order_cases_and_currency() {
        for (lang, home, upper) in [
            (DaDkQwerty, "asdfghjklæø", "ASDFGHJKLÆØ"),
            (NbNoQwerty, "asdfghjkløæ", "ASDFGHJKLØÆ"),
            (SvSeQwerty, "asdfghjklöä", "ASDFGHJKLÖÄ"),
            (FiFiQwerty, "asdfghjklöä", "ASDFGHJKLÖÄ"),
        ] {
            let m = matrix(lang).unwrap();
            let base = m.compact_rows(false, false);
            let shift = m.compact_rows(true, false);
            assert_eq!(&base[1], "qwertyuiopå¨'");
            assert_eq!(&base[2], home);
            assert_eq!(&shift[2], upper);
            assert_eq!(&m.compact_rows(false, true)[2], upper);
            assert_eq!(&m.compact_rows(true, true)[2], home);
            assert_eq!(shift[1].chars().nth(10), Some('Å'));
            assert_eq!(shift[0].chars().nth(4), Some('¤'));
            assert!(compact_symbols(lang).concat().contains('$'));
            assert_eq!(m.compact_rows(false, true)[0], base[0]);
        }
        for lang in [DeDeQwertz, FrFrAzerty, EsEsQwerty] {
            assert_eq!(symbols(lang), &SYMBOLS);
        }
    }
}

impl Matrix {
    /// The compact desktop keyboard emits these exact faces. No separate
    /// locale-specific compact key table can drift from the game overlay.
    pub(super) fn compact_rows(&self, shift: bool, caps: bool) -> [String; 4] {
        let face = |lo, hi| first_char(legends(lo, hi, shift, caps).0);
        [
            self.row0.iter().map(|&(lo, hi)| face(lo, hi)).collect(),
            self.row1.iter().map(|&(lo, hi, _)| face(lo, hi)).collect(),
            self.row2.iter().map(|&(lo, hi)| face(lo, hi)).collect(),
            self.row3.iter().map(|&(lo, hi)| face(lo, hi)).collect(),
        ]
    }
}
