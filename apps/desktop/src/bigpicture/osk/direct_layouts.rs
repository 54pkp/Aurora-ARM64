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

// Independently authored public ANSI Dvorak/Colemak and Ukrainian/Greek
// alphabetic conventions, projected into the existing virtual matrix.
// All layout IDs remain distinct even when some key rows coincide.
const US_DIGITS: [Pair; 13] = [
    ("`", "~"), ("1", "!"), ("2", "@"), ("3", "#"), ("4", "$"), ("5", "%"),
    ("6", "^"), ("7", "&"), ("8", "*"), ("9", "("), ("0", ")"), ("-", "_"), ("=", "+"),
];
const DV: Matrix = Matrix {
    row0: [("`", "~"), ("1", "!"), ("2", "@"), ("3", "#"), ("4", "$"), ("5", "%"),
        ("6", "^"), ("7", "&"), ("8", "*"), ("9", "("), ("0", ")"), ("[", "{"), ("]", "}")],
    row1: weighted([("'", "\""), (",", "<"), (".", ">"), ("p", "P"), ("y", "Y"),
        ("f", "F"), ("g", "G"), ("c", "C"), ("r", "R"), ("l", "L"), ("/", "?"), ("=", "+"), ("\\", "|")]),
    row2: [("a", "A"), ("o", "O"), ("e", "E"), ("u", "U"), ("i", "I"), ("d", "D"),
        ("h", "H"), ("t", "T"), ("n", "N"), ("s", "S"), ("-", "_")],
    row3: [(";", ":"), ("q", "Q"), ("j", "J"), ("k", "K"), ("x", "X"),
        ("b", "B"), ("m", "M"), ("w", "W"), ("v", "V"), ("z", "Z")],
};
const CO: Matrix = Matrix {
    row0: US_DIGITS,
    row1: weighted([("q", "Q"), ("w", "W"), ("f", "F"), ("p", "P"), ("g", "G"),
        ("j", "J"), ("l", "L"), ("u", "U"), ("y", "Y"), (";", ":"), ("[", "{"), ("]", "}"), ("\\", "|")]),
    row2: [("a", "A"), ("r", "R"), ("s", "S"), ("t", "T"), ("d", "D"), ("h", "H"),
        ("n", "N"), ("e", "E"), ("i", "I"), ("o", "O"), ("'", "\"")],
    row3: [("z", "Z"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
        ("k", "K"), ("m", "M"), (",", "<"), (".", ">"), ("/", "?")],
};
const UK: Matrix = Matrix {
    row0: [("'", "₴"), ("1", "!"), ("2", "\""), ("3", "№"), ("4", ";"), ("5", "%"),
        ("6", ":"), ("7", "?"), ("8", "*"), ("9", "("), ("0", ")"), ("-", "_"), ("=", "+")],
    row1: weighted([("й", "Й"), ("ц", "Ц"), ("у", "У"), ("к", "К"), ("е", "Е"),
        ("н", "Н"), ("г", "Г"), ("ш", "Ш"), ("щ", "Щ"), ("з", "З"), ("х", "Х"), ("ї", "Ї"), ("ґ", "Ґ")]),
    row2: [("ф", "Ф"), ("і", "І"), ("в", "В"), ("а", "А"), ("п", "П"), ("р", "Р"),
        ("о", "О"), ("л", "Л"), ("д", "Д"), ("ж", "Ж"), ("є", "Є")],
    row3: [("я", "Я"), ("ч", "Ч"), ("с", "С"), ("м", "М"), ("и", "И"),
        ("т", "Т"), ("ь", "Ь"), ("б", "Б"), ("ю", "Ю"), (".", ",")],
};
const EL: Matrix = Matrix {
    row0: US_DIGITS,
    row1: weighted([(";", ":"), ("ς", "Σ"), ("ε", "Ε"), ("ρ", "Ρ"), ("τ", "Τ"),
        ("υ", "Υ"), ("θ", "Θ"), ("ι", "Ι"), ("ο", "Ο"), ("π", "Π"), ("[", "{"), ("]", "}"), ("\\", "|")]),
    row2: [("α", "Α"), ("σ", "Σ"), ("δ", "Δ"), ("φ", "Φ"), ("γ", "Γ"), ("η", "Η"),
        ("ξ", "Ξ"), ("κ", "Κ"), ("λ", "Λ"), ("΄", "¨"), ("'", "\"")],
    row3: [("ζ", "Ζ"), ("χ", "Χ"), ("ψ", "Ψ"), ("ω", "Ω"), ("β", "Β"),
        ("ν", "Ν"), ("μ", "Μ"), (",", "<"), (".", ">"), ("/", "?")],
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

// Ukrainian main faces already contain all digits; this layout-local
// page prioritizes the absent ASCII punctuation and both apostrophes.
// Greek uses precomposed tonos/dialytika characters on the same direct
// symbol page in compact and overlay. No dead-key/IME state is implied.
const UK_SYMBOLS: [[char; 8]; 3] = [
    ['#', '$', '&', '/', '<', '>', '@', '['],
    ['\\', ']', '^', '`', '{', '|', '}', '~'],
    ['ʼ', '’', '₴', '€', '£', '«', '»', '…'],
];
const EL_SYMBOLS: [[char; 8]; 3] = [
    ['ά', 'έ', 'ή', 'ί', 'ό', 'ύ', 'ώ', 'ϊ'],
    ['Ά', 'Έ', 'Ή', 'Ί', 'Ό', 'Ύ', 'Ώ', 'ϋ'],
    ['Ϊ', 'Ϋ', 'ΐ', 'ΰ', ';', '·', '€', '£'],
];

pub(super) fn symbols(lang: OskInputLanguage) -> &'static [[char; 8]; 3] {
    match lang {
        OskInputLanguage::DaDkQwerty | OskInputLanguage::NbNoQwerty
        | OskInputLanguage::SvSeQwerty | OskInputLanguage::FiFiQwerty => &NORDIC_SYMBOLS,
        OskInputLanguage::UkUa => &UK_SYMBOLS,
        OskInputLanguage::ElGr => &EL_SYMBOLS,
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
        OskInputLanguage::EnUsDvorak => Some(&DV),
        OskInputLanguage::EnUsColemak => Some(&CO),
        OskInputLanguage::UkUa => Some(&UK),
        OskInputLanguage::ElGr => Some(&EL),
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
    fn w52_alternative_direct_layout_public_rows_cases_and_symbols() {
        for (lang, alphabet, top, home, bottom) in [
            (EnUsDvorak, "abcdefghijklmnopqrstuvwxyz", "',.pyfgcrl/=\\", "aoeuidhtns-", ";qjkxbmwvz"),
            (EnUsColemak, "abcdefghijklmnopqrstuvwxyz", "qwfpgjluy;[]\\", "arstdhneio'", "zxcvbkm,./"),
            (UkUa, "абвгґдеєжзиіїйклмнопрстуфхцчшщьюя", "йцукенгшщзхїґ", "фівапролджє", "ячсмитьбю."),
            (ElGr, "αβγδεζηθικλμνξοπρσςτυφχψω", ";ςερτυθιοπ[]\\", "ασδφγηξκλ΄'", "ζχψωβνμ,./"),
        ] {
            let m = matrix(lang).unwrap();
            let plain = m.compact_rows(false, false);
            assert_eq!((&plain[1][..], &plain[2][..], &plain[3][..]), (top, home, bottom));
            let shifted = m.compact_rows(true, false);
            let caps = m.compact_rows(false, true);
            let both = m.compact_rows(true, true);
            for rows in [&plain, &shifted, &caps, &both] {
                assert_eq!(rows.each_ref().map(|r| r.chars().count()), [13, 13, 11, 10]);
                assert!(rows.iter().flat_map(|r| r.chars()).all(|ch| !ch.is_control()));
            }
            let lo = plain.concat();
            let hi = shifted.concat();
            let cap = caps.concat();
            let sym = compact_symbols(lang).concat();
            assert_eq!(sym.chars().count(), 24);
            for letter in alphabet.chars() {
                assert!(lo.contains(letter), "{lang:?}: missing {letter}");
                assert!(hi.contains(letter.to_uppercase().next().unwrap()));
                assert!(cap.contains(letter.to_uppercase().next().unwrap()));
            }
            assert!(('0'..='9').all(|ch| plain[0].contains(ch)));
            assert!(('!'..='~').filter(|ch| ch.is_ascii_punctuation())
                .all(|ch| lo.contains(ch) || hi.contains(ch) || sym.contains(ch)), "{lang:?}");
            assert_eq!(both[0], shifted[0]); // Caps never makes a number-row punctuation face disappear.
        }
        let greek = matrix(ElGr).unwrap();
        assert_eq!(greek.compact_rows(false, false)[1].chars().nth(1), Some('ς'));
        assert_eq!(greek.compact_rows(false, false)[2].chars().nth(1), Some('σ'));
        assert_eq!(greek.compact_rows(true, false)[1].chars().nth(1), Some('Σ'));
        assert_eq!(greek.compact_rows(true, false)[2].chars().nth(1), Some('Σ'));
        assert_eq!(greek.compact_rows(true, true)[1].chars().nth(1), Some('ς'));
        assert_eq!(greek.compact_rows(true, true)[2].chars().nth(1), Some('σ'));
        let greek_symbols = compact_symbols(ElGr).concat();
        assert!("άέήίόύώΆΈΉΊΌΎΏϊϋΪΫΐΰ;·".chars().all(|ch| greek_symbols.contains(ch)));
        assert!(compact_symbols(UkUa).concat().contains('ʼ'));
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
