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

// Italian ISO QWERTY projected onto the same compact matrix as DE/ES:
// the physical key beside Enter occupies the last column of the Q row.
const IT: Matrix = Matrix {
    row0: [("\\", "|"), ("1", "!"), ("2", "\""), ("3", "£"), ("4", "$"), ("5", "%"),
        ("6", "&"), ("7", "/"), ("8", "("), ("9", ")"), ("0", "="), ("'", "?"), ("ì", "^")],
    row1: weighted([("q", "Q"), ("w", "W"), ("e", "E"), ("r", "R"), ("t", "T"),
        ("y", "Y"), ("u", "U"), ("i", "I"), ("o", "O"), ("p", "P"), ("è", "é"), ("+", "*"), ("ù", "§")]),
    row2: [("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
        ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), ("ò", "ç"), ("à", "°")],
    row3: [("z", "Z"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
        ("n", "N"), ("m", "M"), (",", ";"), (".", ":"), ("-", "_")],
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
        OskInputLanguage::ItItQwerty => Some(&IT),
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
        "ò" => Some("Ò"), "ì" => Some("Ì"),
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
    fn w53_m55x_weighted_right_key_preserves_native_primary_and_alternate() {
        // A wide edge cap still has the same primary scalar in compact and
        // overlay projection. Its secondary operation must keep the exact
        // alternate even for keys where Shift is not a plain case change.
        for (lang, expected) in [
            (DeDeQwertz, [('#', '\''), ('\'', '#'), ('#', '\''), ('\'', '#')]),
            (FrFrAzerty, [('*', '\u{00b5}'), ('\u{00b5}', '*'), ('*', '\u{00b5}'), ('\u{00b5}', '*')]),
            (ItItQwerty, [('\u{00f9}', '\u{00a7}'), ('\u{00a7}', '\u{00f9}'), ('\u{00d9}', '\u{00a7}'), ('\u{00a7}', '\u{00d9}')]),
            (EsEsQwerty, [('\u{00e7}', '\u{00c7}'), ('\u{00c7}', '\u{00e7}'), ('\u{00c7}', '\u{00e7}'), ('\u{00e7}', '\u{00c7}')]),
            (UkUa, [('\u{0491}', '\u{0490}'), ('\u{0490}', '\u{0491}'), ('\u{0490}', '\u{0491}'), ('\u{0491}', '\u{0490}')]),
        ] {
            let m = matrix(lang).unwrap();
            let (lo, hi, wide) = m.row1[12];
            assert!(wide > m.row1[11].2 && wide.is_finite(), "{lang:?}");
            for ((shift, caps), (tap, hold)) in
                [(false, false), (true, false), (false, true), (true, true)]
                    .into_iter().zip(expected)
            {
                let (primary, secondary) = legends(lo, hi, shift, caps);
                assert_eq!(primary.chars().collect::<Vec<_>>(), [tap], "{lang:?}");
                assert_eq!(secondary.chars().collect::<Vec<_>>(), [hold], "{lang:?}");
                assert_eq!(m.compact_rows(shift, caps)[1].chars().nth(12), Some(tap));
            }
        }
    }

    #[test]
    fn w53_m55x_greek_dialytika_tonos_is_exact_in_both_symbol_projections() {
        // Precomposed dialytika + tonos is one scalar, not plain iota or
        // upsilon. Compact and overlay have different widths but no reordering.
        let italy_before = matrix(ItItQwerty).unwrap().compact_rows(false, true);
        assert_eq!(italy_before[1].chars().last(), Some('\u{00d9}'));
        let compact = compact_symbols(ElGr);
        assert_eq!(compact[3].chars().next(), Some('\u{0390}'));
        assert_eq!(compact[3].chars().nth(1), Some('\u{03b0}'));
        assert_eq!(symbols(ElGr)[2][2..4], ['\u{0390}', '\u{03b0}']);
        assert_eq!(
            compact.concat().chars().collect::<Vec<_>>(),
            symbols(ElGr).iter().flatten().copied().collect::<Vec<_>>()
        );
        assert_eq!(matrix(ItItQwerty).unwrap().compact_rows(false, true), italy_before);

        for lang in [DeDeQwertz, FrFrAzerty, EsEsQwerty, ItItQwerty, DaDkQwerty,
            NbNoQwerty, SvSeQwerty, FiFiQwerty, EnUsDvorak, EnUsColemak, UkUa, ElGr] {
            let m = matrix(lang).unwrap();
            for (lo, hi) in m.row0.into_iter().chain(m.row1.map(|(lo, hi, _)| (lo, hi)))
                .chain(m.row2).chain(m.row3)
            {
                for (shift, caps) in [(false, false), (true, false), (false, true), (true, true)] {
                    let (tap, hold) = legends(lo, hi, shift, caps);
                    for face in [tap, hold] {
                        assert_eq!(face.chars().count(), 1, "{lang:?}: {face:?}");
                        assert!(!first_char(face).is_control(), "{lang:?}: {face:?}");
                    }
                }
            }
        }
    }


    #[test]
    fn w53_m48v_runtime_layout_projection_recovers_across_field_and_catalog_changes() {
        use crate::bigpicture::osk_prefs::OskPreferences;

        // A future entry and duplicate must not break the ordinary one-layout
        // rotation; its letter-only fallback is temporary, never a saved pick.
        let pinyin_only = OskPreferences::from_json(
            r#"{"enabled_languages":["FutureLayout","ZhCnPinyin","ZhCnPinyin"],"current_layout":"ZhCnPinyin","opacity_pct":83}"#,
        );
        assert_eq!(pinyin_only.languages_for_field(true), [ZhCnPinyin]);
        assert_eq!(pinyin_only.selected_layout_for_field(true), Some(ZhCnPinyin));
        assert_eq!(pinyin_only.languages_for_field(false), [EnUsQwerty]);
        assert_eq!(pinyin_only.selected_layout_for_field(false), Some(EnUsQwerty));
        assert_eq!(pinyin_only.selected_layout_for_field(true), Some(ZhCnPinyin));
        assert_eq!(pinyin_only.current_layout, Some(ZhCnPinyin));
        assert_eq!(pinyin_only.opacity_pct, 83);
        let reopened = OskPreferences::try_from_json(&pinyin_only.to_json().unwrap()).unwrap();
        assert_eq!(reopened, pinyin_only);

        // Refill with an explicit choice that isn't the first literal layout.
        // Both allowed field types must keep it, not the old fallback or the
        // first sibling. Its direct map and symbols are usable immediately.
        let restored = OskPreferences::from_json(
            r#"{"enabled_languages":["ZhCnPinyin","UkUa","FutureLayout","ElGr","ElGr"],"current_layout":"ElGr","opacity_pct":83}"#,
        );
        assert_eq!(restored.languages_for_field(true), [ZhCnPinyin, UkUa, ElGr]);
        assert_eq!(restored.languages_for_field(false), [UkUa, ElGr]);
        for allow_pinyin in [false, true] {
            let active = restored.selected_layout_for_field(allow_pinyin).unwrap();
            assert_eq!(active, ElGr);
            assert_eq!(matrix(active).unwrap().compact_rows(false, false)[2], "ασδφγηξκλ΄'");
            assert!(compact_symbols(active).concat().contains('ώ'));
        }

        // If the saved direct choice goes away in the next valid record,
        // use the first remaining known layout, not a guessed locale or EN.
        let retired = OskPreferences::from_json(
            r#"{"enabled_languages":["FutureLayout","UkUa","UkUa"],"current_layout":"ElGr","opacity_pct":83}"#,
        );
        assert_eq!(retired.current_layout, Some(UkUa));
        for allow_pinyin in [false, true] {
            assert_eq!(retired.languages_for_field(allow_pinyin), [UkUa]);
            let active = retired.selected_layout_for_field(allow_pinyin).unwrap();
            assert_eq!(active, UkUa);
            assert_eq!(matrix(active).unwrap().compact_rows(false, false)[2], "фівапролджє");
            assert!(compact_symbols(active).concat().contains('ʼ'));
        }
    }

    #[test]
    fn w52_native_direct_matrix_dimensions_cases_and_symbols() {
        for lang in [DeDeQwertz, FrFrAzerty, EsEsQwerty, ItItQwerty, DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty] {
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
        let it = matrix(ItItQwerty).unwrap();
        assert_eq!(it.compact_rows(false, false)[1], "qwertyuiopè+ù");
        assert_eq!(it.compact_rows(false, false)[2], "asdfghjklòà");
        assert_eq!(it.compact_rows(true, false)[2], "ASDFGHJKLç°");
        assert_eq!(it.compact_rows(false, true)[2], "ASDFGHJKLÒÀ");
        assert_eq!(it.compact_rows(false, true)[0].chars().last(), Some('Ì'));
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

    #[test]
    fn w53_m42b_direct_case_and_symbol_coordinates_preserve_exact_scalars() {
        for (lang, row, col, faces) in [
            (FrFrAzerty, 0, 2, ['é', '2', 'É', '2']),
            (FrFrAzerty, 1, 11, ['$', '£', '$', '£']),
            (DeDeQwertz, 0, 11, ['ß', '?', 'ẞ', '?']),
            (EsEsQwerty, 0, 0, ['º', 'ª', 'º', 'ª']),
            (DaDkQwerty, 0, 4, ['4', '¤', '4', '¤']),
        ] {
            for ((shift, caps), face) in [(false, false), (true, false), (false, true), (true, true)]
                .into_iter()
                .zip(faces)
            {
                assert_eq!(matrix(lang).unwrap().compact_rows(shift, caps)[row].chars().nth(col),
                    Some(face), "{lang:?} at {row}:{col}, shift={shift}, caps={caps}");
            }
        }
        for (lang, flat, face) in [
            (ElGr, 20, '\u{037e}'),
            (ElGr, 21, '\u{0387}'),
            (UkUa, 16, '\u{02bc}'),
            (UkUa, 17, '\u{2019}'),
            (UkUa, 18, '₴'),
            (DaDkQwerty, 19, '$'),
            (FrFrAzerty, 19, '#'),
        ] {
            assert_eq!(symbols(lang)[flat / 8][flat % 8], face);
            assert_eq!(compact_symbols(lang)[flat / 6].chars().nth(flat % 6), Some(face));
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

#[cfg(test)]
mod compact_runtime_tests {
    use super::super::{Key, OskInputLanguage::*, OskPreferences, OskState, Theme, draw_desktop};
    use egui::{Context, Event, Id, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

    struct Compact {
        ctx: Context,
        state: OskState,
        screen: Rect,
        time: f64,
    }

    impl Compact {
        fn frame(&mut self, events: Vec<Event>) -> (Option<Key>, Vec<egui::epaint::ClippedShape>) {
            self.time += 0.05;
            let mut key = None;
            let mut out = self.ctx.run_ui(RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            }, |ui| key = draw_desktop(ui, &mut self.state, &Theme::default(), "Done"));
            crate::test_textures::finish_frame(&self.ctx, &mut out);
            (key, out.shapes)
        }

        fn click(&mut self, id: Id) -> Option<Key> {
            let rect = self.ctx.read_response(id).unwrap().rect;
            assert!(rect.is_positive() && self.screen.contains_rect(rect));
            let pos = rect.center();
            let edge = |pressed| vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            assert_eq!(self.frame(edge(true)).0, None);
            let key = self.frame(edge(false)).0;
            assert_eq!(self.frame(vec![]).0, None, "no replay on next frame");
            key
        }

        fn control(&mut self, index: usize) {
            assert_eq!(self.click(Id::unique(("desk-osk-special", index))), None);
        }

        fn scalar(&mut self, row: usize, col: usize, expected: char) {
            let (key, shapes) = self.frame(vec![]);
            assert_eq!(key, None);
            let id = self.state.compact_cap_id(row, col);
            let hit = self.ctx.read_response(id).unwrap().rect;
            let expected_text = expected.to_string();
            assert!(shapes.iter().any(|shape| {
                let Shape::Text(text) = &shape.shape else { return false };
                let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                text.galley.job.text == expected_text && !text.galley.elided
                    && ink.is_positive() && ink.is_finite() && hit.contains_rect(ink)
                    && shape.clip_rect.contains_rect(ink)
            }), "U+{:04X} must paint inside the current cap", expected as u32);
            assert_eq!(self.click(id), Some(Key::Char(expected)));
        }
    }

    #[test]
    fn w53_m42b_compact_symbols_reentry_switches_exact_locale_face_and_output() {
        for width in [480.0, 720.0] {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            let default_stack = fonts.families[&egui::FontFamily::Proportional].clone();
            for (name, bytes) in [
                ("semibold", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf")[..]),
                ("medium", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Medium.ttf")[..]),
            ] {
                let mut stack = default_stack.clone();
                stack.insert(0, name.into());
                fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
                fonts.families.insert(egui::FontFamily::Name(name.into()), stack);
            }
            ctx.set_fonts(fonts);
            let mut state = OskState::default();
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![ElGr, UkUa, DaDkQwerty, FrFrAzerty],
                current_layout: Some(ElGr),
                ..Default::default()
            });
            state.nav_sounds = false;
            let mut compact = Compact {
                ctx, state, screen: Rect::from_min_size(Pos2::ZERO, vec2(width, 260.0)), time: 1.0,
            };
            assert_eq!(compact.frame(vec![]).0, None);
            assert_eq!(compact.frame(vec![]).0, None);
            assert_eq!(compact.state.current_language(), ElGr);
            compact.control(1); // Symbols
            compact.scalar(3, 2, '\u{037e}');
            compact.scalar(3, 3, '\u{0387}');
            compact.control(1); // ABC
            assert!(!compact.state.symbols);
            compact.control(1); // Re-enter the same symbol layer.
            compact.scalar(3, 2, '\u{037e}');

            compact.control(2); // Real Globe closes Symbols and cycles layout.
            assert_eq!(compact.state.current_language(), UkUa);
            assert!(!compact.state.symbols);
            compact.control(1);
            compact.scalar(2, 4, '\u{02bc}');
            compact.scalar(2, 5, '\u{2019}');
            compact.scalar(3, 0, '₴');

            compact.control(2);
            assert_eq!(compact.state.current_language(), DaDkQwerty);
            assert!(!compact.state.symbols);
            compact.control(0); // Shift
            compact.scalar(0, 4, '¤');
            compact.control(1);
            compact.scalar(3, 1, '$');

            compact.control(2);
            assert_eq!(compact.state.current_language(), FrFrAzerty);
            assert!(!compact.state.symbols && !compact.state.shift);
            compact.scalar(0, 2, 'é');
            // Retained Caps is possible after the other surface set it.
            compact.state.caps = true;
            compact.scalar(0, 2, 'É');
            compact.control(0);
            compact.scalar(0, 2, '2');
            compact.scalar(1, 11, '£');
            compact.control(1);
            compact.scalar(3, 1, '#');

            compact.control(2);
            assert_eq!(compact.state.current_language(), ElGr);
            assert!(!compact.state.symbols && !compact.state.shift);
            compact.control(1);
            compact.scalar(3, 3, '\u{0387}');
        }
    }

    // The existing re-entry test covers the literal desktop compact keyboard.
    // This one covers the real overlay's 3x8 projection, not a focus ID
    // jump for each symbol or a full-height, zero-origin reference screen.
    #[test]
    fn m44i_direct_symbols_short_auto_dock_bottom_row_real_direction_and_touch() {
        use super::super::{Dir, OskInput, OskPositionMode, OverlayAction, SteamExtraPage, draw_overlay};
        use super::super::tests::{m5_steam_context, w41_steam_fixture};
        use crate::bigpicture::input::Press;

        for lang in [ElGr, UkUa, DaDkQwerty] {
            for (host_scale, osk_pct) in [(1.0,100), (1.5,100), (1.5,125)] {
                for field_at_bottom in [false, true] {
                    let ctx = m5_steam_context();
                    let mut fonts = egui::FontDefinitions::default();
                    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                    for (name, bytes, family) in [
                        ("m44i-regular", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Regular.ttf")[..], egui::FontFamily::Proportional),
                        ("m44i-medium", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Medium.ttf")[..], egui::FontFamily::Name("medium".into())),
                        ("m44i-semibold", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf")[..], egui::FontFamily::Name("semibold".into())),
                        ("m44i-bold", &include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf")[..], egui::FontFamily::Name("bold".into())),
                    ] {
                        fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
                        fonts.families.entry(family).or_insert_with(|| fallback.clone()).insert(0, name.into());
                    }
                    ctx.set_fonts(fonts);
                    let screen = Rect::from_min_size(egui::pos2(19.0, 13.0), vec2(660.0, 320.0));
                    let outer = Rect::from_min_max(Pos2::ZERO, screen.max + vec2(23.0, 17.0));
                    let field_y = if field_at_bottom { screen.bottom() - 32.0 } else { screen.top() + 8.0 };
                    let mut state = w41_steam_fixture();
                    state.apply_preferences(OskPreferences {
                        position: OskPositionMode::AutoAvoidFocus, scale_pct: osk_pct,
                        enabled_languages: vec![lang], current_layout: Some(lang),
                        ..Default::default()
                    });
                    state.allow_pinyin(false);
                    state.sync_target(Id::unique("m44i-symbol-owner"), "");
                    let field = Rect::from_min_size(egui::pos2(screen.left()+16.0, field_y), vec2(300.0, 24.0));
                    state.field_rect = Some(field);
                    state.set_steam_extra_page(SteamExtraPage::Symbols);
                    let mut now = 1.0;
                    let mut frame = |state: &mut OskState, events: Vec<Event>, input: OskInput| {
                        now += 0.1;
                        let mut pending = Some(input);
                        let mut result = Vec::new();
                        let mut output = ctx.run_ui(RawInput { screen_rect: Some(outer), time: Some(now),
                            events, ..Default::default() }, |ui| {
                            ui.set_clip_rect(screen);
                            if let Some(input) = pending.take() {
                                result = draw_overlay(state, ui, &Theme::default(), host_scale, screen, now, "Done", input);
                            }
                        });
                        crate::test_textures::finish_frame(&ctx, &mut output);
                        (result, output.shapes)
                    };
                    let idle = OskInput::default;
                    assert!(frame(&mut state, vec![], idle()).0.is_empty());
                    let (actions, shapes) = frame(&mut state, vec![], idle());
                    assert!(actions.is_empty());
                    let page = SteamExtraPage::Symbols;
                    let key_id = |r, c| page.key_id(r, c);
                    let rect_for = |state: &OskState, r, c| state.last_caps.iter()
                        .find(|&&(id, _)| id == key_id(r, c)).expect("live symbol cap").1;
                    let rects: Vec<_> = (0..3).flat_map(|r| (0..8).map(move |c| (r,c)))
                        .map(|(r,c)| rect_for(&state,r,c)).collect();
                    assert!(rects.iter().all(|r| r.is_positive() && r.is_finite() && screen.contains_rect(*r)
                        && r.width() >= 43.99 && r.height() >= 43.99 && !r.intersect(field).is_positive()));
                    for (idx, &rect) in rects.iter().enumerate() {
                        assert!(rects[idx+1..].iter().all(|r| !rect.intersect(*r).is_positive()));
                        let face = super::symbols(lang)[idx / 8][idx % 8].to_string();
                        assert!(shapes.iter().any(|p| {
                            let Shape::Text(text) = &p.shape else { return false };
                            let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                            text.galley.job.text == face && !text.galley.elided
                                && ink.is_positive() && ink.is_finite()
                                && rect.contains_rect(ink) && p.clip_rect.contains_rect(ink)
                        }), "{lang:?} @ {host_scale}: missing exact symbol {face:?}");
                    }
                    // A single initial visible anchor; all 8 bottom-row targets
                    // are reached using ordinary directional input, never direct
                    // per-key focus assignment. The next frame emits that key.
                    let dir = |d| {
                        let mut input = idle();
                        input.handle_press(Press::Move(d), false);
                        input
                    };
                    let confirm = || {
                        let mut input = idle();
                        input.handle_press(Press::A, false);
                        input
                    };
                    state.focus.current = Some(key_id(0,0));
                    for r in 1..=2 {
                        assert!(frame(&mut state, vec![], dir(Dir::Down)).0.is_empty());
                        assert_eq!(state.focus.current, Some(key_id(r,0)), "{lang:?} @ {host_scale}: row {r}");
                    }
                    for col in 0..8 {
                        assert_eq!(state.focus.current, Some(key_id(2,col)));
                        let face = super::symbols(lang)[2][col];
                        assert_eq!(frame(&mut state, vec![], confirm()).0, [OverlayAction::Char(face)]);
                        assert!(frame(&mut state, vec![], idle()).0.is_empty());
                        if col != 7 {
                            assert!(frame(&mut state, vec![], dir(Dir::Right)).0.is_empty());
                        }
                    }
                    assert!(frame(&mut state, vec![], dir(Dir::Right)).0.is_empty());
                    assert_eq!(state.focus.current, Some(key_id(2,0)), "right edge wraps within the symbol row, never to the footer");
                    // Hit the same currently registered row by native touch
                    // edges, not a synthetic focus selection. Press only arms.
                    let touch = |pos, finger, pressed| vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE },
                        Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(finger),
                            phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End }, pos, force: None },
                    ];
                    for col in 0..8 {
                        let pos = rect_for(&state, 2, col).center();
                        assert!(frame(&mut state, touch(pos, col as u64+1, true), idle()).0.is_empty());
                        assert_eq!(frame(&mut state, touch(pos, col as u64+1, false), idle()).0,
                            [OverlayAction::Char(super::symbols(lang)[2][col])]);
                        assert!(frame(&mut state, vec![], idle()).0.is_empty());
                    }
                    // A seam is not either neighboring key; do not turn a
                    // margin contact into a symbol or submit.
                    let a = rect_for(&state, 2, 6);
                    let b = rect_for(&state, 2, 7);
                    assert!(a.right() < b.left());
                    let seam = egui::pos2((a.right()+b.left())*0.5, a.center().y);
                    assert!(frame(&mut state, touch(seam, 20, true), idle()).0.is_empty());
                    assert!(frame(&mut state, touch(seam, 20, false), idle()).0.is_empty());
                    assert!(frame(&mut state, vec![], idle()).0.is_empty());
                }
            }
        }
    }
}


#[cfg(test)]
mod m51l_overlay_emoji_language_reentry {
    use super::super::{
        OskInput, OskInputLanguage::{EnUsQwerty, ZhCnPinyin}, OskPreferences,
        OskState, OverlayAction, SteamExtraPage, Theme, EMOJI_DEV, EMOJI_FACES,
        EMOJI_RAINBOW, apply_overlay_action, draw_overlay, emoji_category_id,
        emoji_layout_key_id, emoji_page_id,
    };
    use super::super::tests::{m5_steam_context, w41_cap_rect, w41_steam_fixture};
    use egui::{Event, Id, Modifiers, PointerButton, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};

    // Real host route: after the last Faces page the actual Globe changes
    // input language and returns to Keyboard. Reopen through the actual
    // Emoji button, not a retained previous page or a synthetic glyph ID.
    #[test]
    fn w53_m51l_globe_from_last_emoji_page_reopens_current_unicode_and_touch() {
        for (initial, next) in [(EnUsQwerty,ZhCnPinyin),(ZhCnPinyin,EnUsQwerty)] {
            let ctx = m5_steam_context();
            let screen = Rect::from_min_size(pos2(19.0, 13.0), vec2(1280.0, 720.0));
            let mut state = w41_steam_fixture();
            let owner = Id::unique("m51l-overlay-lang");
            let mut text = String::new();
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![EnUsQwerty,ZhCnPinyin], current_layout:Some(initial),
                ..Default::default()
            });
            state.allow_pinyin(true);
            state.sync_target(owner, &text);
            state.set_active_layout(initial);
            state.select_emoji_category(5);
            let mut now = 1.0;
            let mut frame = |state: &mut OskState, events: Vec<Event>, input: OskInput| {
                now+=0.1;
                let mut input = Some(input);
                let mut actions=Vec::new();
                let mut out=ctx.run_ui(RawInput {
                    screen_rect:Some(screen),time:Some(now),events,focused:true,..Default::default()
                }, |ui| {
                    if let Some(input)=input.take(){
                        actions=draw_overlay(state,ui,&Theme::default(),1.25,screen,now,"Done",input);
                    }
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                actions
            };
            let idle = OskInput::default;
            let a = || OskInput{confirm:true,..idle()};
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert!(frame(&mut state,vec![],idle()).is_empty());
            state.focus.current=Some(emoji_page_id(true));
            assert!(frame(&mut state,vec![],a()).is_empty());
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert_eq!(state.steam_emoji_page,1);
            assert!(!state.focus.exists(EMOJI_FACES[0].id()));
            assert!(!state.focus.exists(emoji_page_id(true)));
            assert!(state.focus.exists(EMOJI_DEV.id()));
            state.focus.current=Some(EMOJI_DEV.id());
            let actions=frame(&mut state,vec![],a());
            assert_eq!(actions,EMOJI_DEV.0.chars().map(OverlayAction::Char).collect::<Vec<_>>());
            for action in actions {apply_overlay_action(&mut state,&mut text,action,None,false);}
            assert_eq!(text,EMOJI_DEV.0);
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert!(state.focus.exists(emoji_layout_key_id()));
            state.focus.current=Some(emoji_layout_key_id());
            assert!(frame(&mut state,vec![],a()).is_empty());
            assert_eq!(state.current_language(),next);
            assert_eq!(state.steam_extra_page,SteamExtraPage::Keyboard);
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert!(!state.focus.exists(EMOJI_DEV.id()));
            assert!(!state.focus.exists(emoji_page_id(false)));
            let entry=SteamExtraPage::Emoji.entry_id();
            assert!(state.focus.exists(entry));
            state.focus.current=Some(entry);
            assert!(frame(&mut state,vec![],a()).is_empty());
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert_eq!(state.steam_emoji_page,0);
            state.focus.current=Some(emoji_category_id(12));
            assert!(frame(&mut state,vec![],a()).is_empty());
            assert!(frame(&mut state,vec![],idle()).is_empty());
            assert!(!state.focus.exists(EMOJI_DEV.id()));
            assert!(state.focus.exists(EMOJI_RAINBOW.id()));
            let pos=w41_cap_rect(&state,EMOJI_RAINBOW.id()).center();
            let edge=|pressed| vec![
                Event::PointerMoved(pos),
                Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE},
                Event::Touch{device_id:TouchDeviceId(1),id:TouchId(71),
                    phase:if pressed {TouchPhase::Start}else{TouchPhase::End},pos,force:None},
            ];
            assert!(frame(&mut state,edge(true),idle()).is_empty());
            let actions=frame(&mut state,edge(false),idle());
            assert_eq!(actions,EMOJI_RAINBOW.0.chars().map(OverlayAction::Char).collect::<Vec<_>>());
            for action in actions {apply_overlay_action(&mut state,&mut text,action,None,false);}
            assert_eq!(text,format!("{}{}",EMOJI_DEV.0,EMOJI_RAINBOW.0));
            apply_overlay_action(&mut state,&mut text,OverlayAction::Backspace,None,false);
            assert_eq!(text,EMOJI_DEV.0,"variation selector and ZWJ are one grapheme");
            apply_overlay_action(&mut state,&mut text,OverlayAction::Backspace,None,false);
            assert!(text.is_empty(),"developer ZWJ remains one grapheme");
        }
    }
}
