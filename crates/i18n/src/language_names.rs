//! Display names and canonical facet identities for language metadata
//! supplied by games. This catalog is authored here from ordinary language
//! names, not Valve localization resources.
use crate::Lang;
use std::borrow::Cow;

fn known_language(key: &str) -> Option<(&'static str, [&'static str; 5])> {
    // English, French, Spanish, Russian, Simplified Chinese. Less common
    // languages have an explicit readable English fallback, never a Steam key.
    macro_rules! names { ($en:literal,$fr:literal,$es:literal,$ru:literal,$zh:literal) => {
        [$en,$fr,$es,$ru,$zh]
    }; }
    macro_rules! fallback { ($en:literal,$zh:literal) => { [$en,$en,$en,$en,$zh] }; }
    Some(match key {
        "english" | "en" => ("english", names!("English","Anglais","Inglés","Английский","英语")),
        "french" | "fr" => ("french", names!("French","Français","Francés","Французский","法语")),
        "german" | "de" => ("german", names!("German","Allemand","Alemán","Немецкий","德语")),
        "spanish" | "es" | "es-es" | "es_es" => ("spanish", names!("Spanish (Spain)","Espagnol (Espagne)","Español (España)","Испанский (Испания)","西班牙语（西班牙）")),
        "latam" | "spanish_latin_america" | "spanish (latin america)" | "es-419" | "es_419" => ("latam", names!("Spanish (Latin America)","Espagnol (Amérique latine)","Español (Latinoamérica)","Испанский (Латинская Америка)","西班牙语（拉丁美洲）")),
        "italian" | "it" => ("italian", names!("Italian","Italien","Italiano","Итальянский","意大利语")),
        "portuguese" | "pt" | "pt-pt" | "pt_pt" => ("portuguese", names!("Portuguese (Portugal)","Portugais (Portugal)","Portugués (Portugal)","Португальский (Португалия)","葡萄牙语（葡萄牙）")),
        "brazilian" | "brazilian portuguese" | "pt-br" | "pt_br" => ("brazilian", names!("Portuguese (Brazil)","Portugais (Brésil)","Portugués (Brasil)","Португальский (Бразилия)","葡萄牙语（巴西）")),
        "russian" | "ru" => ("russian", names!("Russian","Russe","Ruso","Русский","俄语")),
        "schinese" | "sc_schinese" | "sc-schinese" | "simplified chinese" | "zh-cn" | "zh_cn" | "zh-hans" | "zh_hans" => ("schinese", names!("Simplified Chinese","Chinois simplifié","Chino simplificado","Китайский (упрощённый)","简体中文")),
        "tchinese" | "traditional chinese" | "zh-tw" | "zh_tw" | "zh-hant" | "zh_hant" => ("tchinese", names!("Traditional Chinese","Chinois traditionnel","Chino tradicional","Китайский (традиционный)","繁体中文")),
        "japanese" | "ja" => ("japanese", names!("Japanese","Japonais","Japonés","Японский","日语")),
        "koreana" | "korean" | "ko" => ("koreana", names!("Korean","Coréen","Coreano","Корейский","韩语")),
        "polish" | "pl" => ("polish", names!("Polish","Polonais","Polaco","Польский","波兰语")),
        "dutch" | "nl" => ("dutch", names!("Dutch","Néerlandais","Neerlandés","Нидерландский","荷兰语")),
        "danish" | "da" => ("danish", names!("Danish","Danois","Danés","Датский","丹麦语")),
        "swedish" | "sv" => ("swedish", names!("Swedish","Suédois","Sueco","Шведский","瑞典语")),
        "norwegian" | "no" => ("norwegian", names!("Norwegian","Norvégien","Noruego","Норвежский","挪威语")),
        "finnish" | "fi" => ("finnish", names!("Finnish","Finnois","Finés","Финский","芬兰语")),
        "czech" | "cs" => ("czech", names!("Czech","Tchèque","Checo","Чешский","捷克语")),
        "hungarian" | "hu" => ("hungarian", names!("Hungarian","Hongrois","Húngaro","Венгерский","匈牙利语")),
        "romanian" | "ro" => ("romanian", names!("Romanian","Roumain","Rumano","Румынский","罗马尼亚语")),
        "bulgarian" | "bg" => ("bulgarian", names!("Bulgarian","Bulgare","Búlgaro","Болгарский","保加利亚语")),
        "greek" | "el" => ("greek", names!("Greek","Grec","Griego","Греческий","希腊语")),
        "turkish" | "tr" => ("turkish", names!("Turkish","Turc","Turco","Турецкий","土耳其语")),
        "arabic" | "ar" => ("arabic", names!("Arabic","Arabe","Árabe","Арабский","阿拉伯语")),
        "thai" | "th" => ("thai", names!("Thai","Thaï","Tailandés","Тайский","泰语")),
        "indonesian" | "id" => ("indonesian", names!("Indonesian","Indonésien","Indonesio","Индонезийский","印度尼西亚语")),
        "vietnamese" | "vi" => ("vietnamese", names!("Vietnamese","Vietnamien","Vietnamita","Вьетнамский","越南语")),
        "ukrainian" | "uk" => ("ukrainian", names!("Ukrainian","Ukrainien","Ucraniano","Украинский","乌克兰语")),
        "turkmen" | "tk" => ("turkmen", names!("Turkmen","Turkmène","Turcomano","Туркменский","土库曼语")),
        "urdu" | "ur" => ("urdu", names!("Urdu","Ourdou","Urdu","Урду","乌尔都语")),
        "uyghur" | "uighur" | "ug" => ("uyghur", names!("Uyghur","Ouïghour","Uigur","Уйгурский","维吾尔语")),
        "uzbek" | "uz" => ("uzbek", names!("Uzbek","Ouzbek","Uzbeko","Узбекский","乌兹别克语")),
        "valencian" => ("valencian", names!("Valencian","Valencien","Valenciano","Валенсийский","瓦伦西亚语")),
        "welsh" | "cy" => ("welsh", names!("Welsh","Gallois","Galés","Валлийский","威尔士语")),
        "wolof" | "wo" => ("wolof", names!("Wolof","Wolof","Wolof","Волоф","沃洛夫语")),
        "xhosa" | "xh" => ("xhosa", names!("Xhosa","Xhosa","Xhosa","Коса","科萨语")),
        "yoruba" | "yo" => ("yoruba", names!("Yoruba","Yoruba","Yoruba","Йоруба","约鲁巴语")),
        "zulu" | "zu" => ("zulu", names!("Zulu","Zoulou","Zulú","Зулу","祖鲁语")),
        "afrikaans" => ("afrikaans", fallback!("Afrikaans","南非荷兰语")),
        "albanian" => ("albanian", fallback!("Albanian","阿尔巴尼亚语")),
        "amharic" => ("amharic", fallback!("Amharic","阿姆哈拉语")),
        "armenian" => ("armenian", fallback!("Armenian","亚美尼亚语")),
        "assamese" => ("assamese", fallback!("Assamese","阿萨姆语")),
        "azerbaijani" => ("azerbaijani", fallback!("Azerbaijani","阿塞拜疆语")),
        "basque" => ("basque", fallback!("Basque","巴斯克语")),
        "belarusian" => ("belarusian", fallback!("Belarusian","白俄罗斯语")),
        "bengali" | "bangla" => ("bengali", fallback!("Bengali","孟加拉语")),
        "bosnian" => ("bosnian", fallback!("Bosnian","波斯尼亚语")),
        "breton" => ("breton", fallback!("Breton","布列塔尼语")),
        "burmese" => ("burmese", fallback!("Burmese","缅甸语")),
        "catalan" => ("catalan", names!("Catalan","Catalan","Catalán","Каталанский","加泰罗尼亚语")),
        "croatian" => ("croatian", fallback!("Croatian","克罗地亚语")),
        "esperanto" => ("esperanto", fallback!("Esperanto","世界语")),
        "estonian" => ("estonian", names!("Estonian","Estonien","Estonio","Эстонский","爱沙尼亚语")),
        "filipino" => ("filipino", fallback!("Filipino","菲律宾语")),
        "galician" => ("galician", fallback!("Galician","加利西亚语")),
        "georgian" => ("georgian", fallback!("Georgian","格鲁吉亚语")),
        "gujarati" => ("gujarati", fallback!("Gujarati","古吉拉特语")),
        "hausa" => ("hausa", fallback!("Hausa","豪萨语")),
        "hebrew" => ("hebrew", names!("Hebrew","Hébreu","Hebreo","Иврит","希伯来语")),
        "hindi" => ("hindi", names!("Hindi","Hindi","Hindi","Хинди","印地语")),
        "icelandic" => ("icelandic", fallback!("Icelandic","冰岛语")),
        "igbo" => ("igbo", fallback!("Igbo","伊博语")),
        "irish" => ("irish", names!("Irish","Irlandais","Irlandés","Ирландский","爱尔兰语")),
        "javanese" => ("javanese", fallback!("Javanese","爪哇语")),
        "kannada" => ("kannada", fallback!("Kannada","卡纳达语")),
        "kazakh" => ("kazakh", fallback!("Kazakh","哈萨克语")),
        "khmer" => ("khmer", fallback!("Khmer","高棉语")),
        "kinyarwanda" => ("kinyarwanda", fallback!("Kinyarwanda","卢旺达语")),
        "kyrgyz" | "kirghiz" => ("kyrgyz", fallback!("Kyrgyz","吉尔吉斯语")),
        "kurdish" => ("kurdish", fallback!("Kurdish","库尔德语")),
        "lao" => ("lao", fallback!("Lao","老挝语")),
        "latvian" => ("latvian", fallback!("Latvian","拉脱维亚语")),
        "lithuanian" => ("lithuanian", fallback!("Lithuanian","立陶宛语")),
        "luxembourgish" => ("luxembourgish", fallback!("Luxembourgish","卢森堡语")),
        "macedonian" => ("macedonian", fallback!("Macedonian","马其顿语")),
        "malay" => ("malay", names!("Malay","Malais","Malayo","Малайский","马来语")),
        "malayalam" => ("malayalam", fallback!("Malayalam","马拉雅拉姆语")),
        "maltese" => ("maltese", fallback!("Maltese","马耳他语")),
        "maori" => ("maori", fallback!("Māori","毛利语")),
        "marathi" => ("marathi", fallback!("Marathi","马拉地语")),
        "mongolian" => ("mongolian", fallback!("Mongolian","蒙古语")),
        "nepali" => ("nepali", fallback!("Nepali","尼泊尔语")),
        "odia" | "oriya" => ("odia", fallback!("Odia","奥里亚语")),
        "pashto" => ("pashto", fallback!("Pashto","普什图语")),
        "persian" | "farsi" => ("persian", names!("Persian","Persan","Persa","Персидский","波斯语")),
        "punjabi" => ("punjabi", fallback!("Punjabi","旁遮普语")),
        "romansh" => ("romansh", fallback!("Romansh","罗曼什语")),
        "samoan" => ("samoan", fallback!("Samoan","萨摩亚语")),
        "sanskrit" => ("sanskrit", fallback!("Sanskrit","梵语")),
        "scots" => ("scots", fallback!("Scots","低地苏格兰语")),
        "scottishgaelic" | "scottish gaelic" => ("scottishgaelic", fallback!("Scottish Gaelic","苏格兰盖尔语")),
        "serbian" => ("serbian", names!("Serbian","Serbe","Serbio","Сербский","塞尔维亚语")),
        "shona" => ("shona", fallback!("Shona","绍纳语")),
        "sindhi" => ("sindhi", fallback!("Sindhi","信德语")),
        "sinhala" | "sinhalese" => ("sinhala", fallback!("Sinhala","僧伽罗语")),
        "slovak" => ("slovak", names!("Slovak","Slovaque","Eslovaco","Словацкий","斯洛伐克语")),
        "slovenian" => ("slovenian", fallback!("Slovenian","斯洛文尼亚语")),
        "somali" => ("somali", fallback!("Somali","索马里语")),
        "swahili" => ("swahili", fallback!("Swahili","斯瓦希里语")),
        "tagalog" => ("tagalog", fallback!("Tagalog","他加禄语")),
        "tajik" => ("tajik", fallback!("Tajik","塔吉克语")),
        "tamil" => ("tamil", fallback!("Tamil","泰米尔语")),
        "tatar" => ("tatar", fallback!("Tatar","鞑靼语")),
        "telugu" => ("telugu", fallback!("Telugu","泰卢固语")),
        "tibetan" => ("tibetan", fallback!("Tibetan","藏语")),
        "yiddish" => ("yiddish", fallback!("Yiddish","意第绪语")),
        _ => return None,
    })
}

/// Canonical Steam key for a known library language alias, or `None` for
/// unknown/custom values so they are never merged by display caption alone.
pub fn canonical_library_language(raw: &str) -> Option<&'static str> {
    let key = raw.trim().to_ascii_lowercase();
    known_language(key.as_str()).map(|(canonical, _)| canonical)
}

/// Stable facet identity for a library language metadata value. Known aliases
/// of the same language share one canonical key, while script variants,
/// regional variants, and unknown values stay distinct.
pub fn library_language_key(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    let lowered = trimmed.to_ascii_lowercase();
    if let Some((canonical, _)) = known_language(lowered.as_str()) {
        Cow::Borrowed(canonical)
    } else if lowered == trimmed {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(lowered)
    }
}

/// True when two library language metadata values denote the same facet
/// identity. Empty or whitespace-only values never match.
pub fn library_languages_match(a: &str, b: &str) -> bool {
    let a = library_language_key(a);
    let b = library_language_key(b);
    !a.is_empty() && a == b
}

pub fn library_language_name(lang: Lang, raw: &str) -> Cow<'_, str> {
    let key = raw.trim().to_ascii_lowercase();
    let Some((_, labels)) = known_language(key.as_str()) else {
        return unknown_name(lang, raw);
    };
    Cow::Borrowed(labels[match lang {
        Lang::English=>0, Lang::French=>1, Lang::Spanish=>2, Lang::Russian=>3, Lang::SimplifiedChinese=>4,
    }])
}

fn unknown_name(lang: Lang, raw: &str) -> Cow<'_,str> {
    // Unknown metadata is still a distinct facet. Make only its caption
    // readable, retain legitimate non-Latin text (including joining marks).
    let mut label=String::new();
    for c in raw.chars() {
        if c.is_whitespace() || c=='_' {
            if !label.is_empty() && !label.ends_with(' ') {label.push(' ');}
        } else if !c.is_control() && !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{200b}'|'\u{feff}') {
            label.push(c);
        }
    }
    let label=label.trim_end();
    if label.is_empty() {
        return Cow::Borrowed(match lang {
            Lang::English=>"Unknown language",Lang::French=>"Langue inconnue",Lang::Spanish=>"Idioma desconocido",
            Lang::Russian=>"Неизвестный язык",Lang::SimplifiedChinese=>"未知语言",
        });
    }
    // Capitalize a simple ASCII key; never title-case or transliterate an
    // unrecognized real name in another script.
    if label.is_ascii() && label.as_bytes()[0].is_ascii_lowercase() {
        let mut readable=label.to_owned();
        readable[0..1].make_ascii_uppercase();
        Cow::Owned(readable)
    } else if label==raw {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(label.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m24p_language_names_zh_tail_and_common_steam_languages() {
        let names=[
            ("turkmen","土库曼语"),("ukrainian","乌克兰语"),("urdu","乌尔都语"),("uyghur","维吾尔语"),
            ("uzbek","乌兹别克语"),("valencian","瓦伦西亚语"),("vietnamese","越南语"),("welsh","威尔士语"),
            ("wolof","沃洛夫语"),("xhosa","科萨语"),("yoruba","约鲁巴语"),("zulu","祖鲁语"),
            ("english","英语"),("schinese","简体中文"),("tchinese","繁体中文"),("koreana","韩语"),
            ("brazilian","葡萄牙语（巴西）"),("latam","西班牙语（拉丁美洲）"),("japanese","日语"),
        ];
        for (key,name) in names {
            assert_eq!(library_language_name(Lang::SimplifiedChinese,key),name);
            for lang in Lang::ALL {
                let result=library_language_name(lang,key);
                assert!(!result.is_empty() && result!=key, "raw key: {key} / {lang:?}");
            }
        }
        assert_eq!(library_language_name(Lang::French,"GERMAN"),"Allemand");
        assert_eq!(library_language_name(Lang::Spanish,"german"),"Alemán");
        assert_eq!(library_language_name(Lang::Russian,"german"),"Немецкий");
        assert_eq!(library_language_name(Lang::French,"maori"),"Māori");
    }

    #[test]
    fn m29d_shared_names_preserve_existing_game_labels() {
        for (key, former_label) in [
            ("malay", "Malay"), ("catalan", "Catalan"), ("irish", "Irish"), ("persian", "Persian"),
        ] {
            for lang in Lang::ALL {
                assert_eq!(library_language_name(lang, key), crate::tr_for_language(lang, former_label));
            }
        }
    }

    #[test]
    fn m24p_unknown_language_caption_preserves_scripts_and_sanitizes_invisible_controls() {
        for original in ["العربية","Հայերեն","हिन्दी","ಕನ್ನಡ","日本語"] {
            assert_eq!(library_language_name(Lang::SimplifiedChinese,original),original);
        }
        assert_eq!(library_language_name(Lang::English,"  unknown_language  "),"Unknown language");
        assert_eq!(library_language_name(Lang::Russian,"\u{202e}\u{2069}\u{0000}"),"Неизвестный язык");
        assert_eq!(library_language_name(Lang::SimplifiedChinese,"\u{202e}Visible\nName\u{2069}"),"Visible Name");
        let long="R".repeat(300);
        assert_eq!(library_language_name(Lang::SimplifiedChinese,&long),long.as_str());
        assert_eq!(library_language_name(Lang::English,"  BRAZILIAN  "),"Portuguese (Brazil)");
    }

    #[test]
    fn m27n_canonical_language_aliases_merge_without_collapsing_variants_or_unknowns() {
        for (aliases, expected) in [
            (&["koreana", "korean", "ko", "  KOREAN "][..], "koreana"),
            (&["schinese", "sc_schinese", "sc-schinese", "Simplified Chinese", "zh-cn", "zh_cn", "zh-hans", "zh_hans"], "schinese"),
            (&["tchinese", "Traditional Chinese", "zh-tw", "zh_tw", "zh-hant", "zh_hant"], "tchinese"),
            (&["portuguese", "pt", "pt-pt", "pt_pt"], "portuguese"),
            (&["brazilian", "Brazilian Portuguese", "pt-br", "pt_br"], "brazilian"),
            (&["latam", "spanish_latin_america", "Spanish (Latin America)", "es-419", "es_419"], "latam"),
            (&["spanish", "es"], "spanish"),
            (&["bengali", "bangla"], "bengali"),
            (&["persian", "farsi"], "persian"),
            (&["uyghur", "uighur", "ug"], "uyghur"),
        ] {
            for alias in aliases {
                assert_eq!(canonical_library_language(alias), Some(expected));
                assert_eq!(library_language_key(alias), expected);
                assert!(library_languages_match(alias, expected));
                assert!(library_languages_match(expected, alias));
            }
        }
        // Script variants, regional variants, and unknown values never collapse.
        for (left, right) in [
            ("schinese", "tchinese"),
            ("zh-cn", "zh-tw"),
            ("schinese", "zh"),
            ("tchinese", "zh-hk"),
            ("spanish", "latam"),
            ("es", "es-419"),
            ("portuguese", "brazilian"),
            ("pt-pt", "pt-br"),
            ("english", "en-us"),
            ("en-us", "en-gb"),
            ("french", "fr-ca"),
            ("catalan", "valencian"),
            ("filipino", "tagalog"),
            ("koreana", "韩语"),
            ("foo_bar", "foo bar"),
            ("\u{202e}custom", "custom"),
            ("\u{202e}", "\u{200b}"),
            ("   ", "   "),
            ("", "koreana"),
        ] {
            assert!(!library_languages_match(left, right), "{left:?} must not match {right:?}");
        }
        // Unknown values that share a sanitized display name still keep distinct keys.
        assert_eq!(library_language_name(Lang::English, "foo_bar"), "Foo bar");
        assert_eq!(library_language_name(Lang::English, "foo bar"), "Foo bar");
        assert_eq!(canonical_library_language("foo_bar"), None);
        assert_ne!(library_language_key("foo_bar"), library_language_key("foo bar"));
    }
}


#[cfg(test)]
mod m46r_locale_fallback {
    use super::*;

    #[test]
    fn spain_tags_use_the_same_localized_facet_as_the_spain_key() {
        for alias in ["es-ES", "  ES_es  "] {
            assert_eq!(canonical_library_language(alias), Some("spanish"), "{alias:?}");
            assert!(library_languages_match(alias, "es"));
            assert!(!library_languages_match(alias, "es-419"));
        }
        for (lang, expected) in [
            (Lang::English, "Spanish (Spain)"), (Lang::French, "Espagnol (Espagne)"),
            (Lang::Spanish, "Español (España)"), (Lang::Russian, "Испанский (Испания)"),
            (Lang::SimplifiedChinese, "西班牙语（西班牙）"),
        ] {
            assert_eq!(library_language_name(lang, "es-ES"), expected);
            assert_ne!(library_language_name(lang, "es-419"), expected);
        }
    }

    #[test]
    fn english_fallback_and_variant_distinctions_survive_ui_language_switch() {
        for (ui_lang, fallback) in [
            (Lang::English, "Māori"), (Lang::French, "Māori"), (Lang::Spanish, "Māori"),
            (Lang::Russian, "Māori"), (Lang::SimplifiedChinese, "毛利语"),
        ] {
            assert_eq!(library_language_name(ui_lang, "maori"), fallback);
            for (a, b) in [("zh-hans", "zh-hant"), ("pt-pt", "pt-br"), ("es", "es-419")] {
                assert_ne!(library_language_name(ui_lang, a), library_language_name(ui_lang, b));
                assert!(!library_languages_match(a, b));
            }
        }
    }

    #[test]
    fn unknown_spain_lookalikes_do_not_become_known_facets() {
        for tag in ["es-XX", "es-ES-x-synthetic", "es--ES", "Spanish (Spain)"] {
            assert_eq!(canonical_library_language(tag), None);
            assert!(!library_languages_match(tag, "es"));
        }
        assert_eq!(library_language_name(Lang::French, "es-XX"), "Es-XX");
        assert_eq!(library_language_name(Lang::Russian, "언어_합성"), "언어 합성");
        assert!(!library_languages_match("언어_합성", "언어 합성"));
    }
}
