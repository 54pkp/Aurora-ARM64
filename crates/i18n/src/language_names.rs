//! Display-only names for language facets supplied by game metadata.
//! This catalog is authored here from ordinary language names, not Valve
//! localization resources. It does not canonicalize, match or persist keys.
use crate::Lang;
use std::borrow::Cow;

pub fn library_language_name(lang: Lang, raw: &str) -> Cow<'_, str> {
    let key = raw.trim().to_ascii_lowercase();
    // English, French, Spanish, Russian, Simplified Chinese. Less common
    // languages have an explicit readable English fallback, never a Steam key.
    macro_rules! names { ($en:literal,$fr:literal,$es:literal,$ru:literal,$zh:literal) => {
        [$en,$fr,$es,$ru,$zh]
    }; }
    macro_rules! fallback { ($en:literal,$zh:literal) => { [$en,$en,$en,$en,$zh] }; }
    let labels = match key.as_str() {
        "english" | "en" => names!("English","Anglais","Inglés","Английский","英语"),
        "french" | "fr" => names!("French","Français","Francés","Французский","法语"),
        "german" | "de" => names!("German","Allemand","Alemán","Немецкий","德语"),
        "spanish" | "es" => names!("Spanish (Spain)","Espagnol (Espagne)","Español (España)","Испанский (Испания)","西班牙语（西班牙）"),
        "latam" | "spanish_latin_america" | "spanish (latin america)" | "es-419" | "es_419" => names!("Spanish (Latin America)","Espagnol (Amérique latine)","Español (Latinoamérica)","Испанский (Латинская Америка)","西班牙语（拉丁美洲）"),
        "italian" | "it" => names!("Italian","Italien","Italiano","Итальянский","意大利语"),
        "portuguese" | "pt" | "pt-pt" => names!("Portuguese (Portugal)","Portugais (Portugal)","Portugués (Portugal)","Португальский (Португалия)","葡萄牙语（葡萄牙）"),
        "brazilian" | "brazilian portuguese" | "pt-br" | "pt_br" => names!("Portuguese (Brazil)","Portugais (Brésil)","Portugués (Brasil)","Португальский (Бразилия)","葡萄牙语（巴西）"),
        "russian" | "ru" => names!("Russian","Russe","Ruso","Русский","俄语"),
        "schinese" | "sc_schinese" | "sc-schinese" | "simplified chinese" | "zh-cn" | "zh_cn" | "zh-hans" | "zh_hans" => names!("Simplified Chinese","Chinois simplifié","Chino simplificado","Китайский (упрощённый)","简体中文"),
        "tchinese" | "traditional chinese" | "zh-tw" | "zh_tw" | "zh-hant" | "zh_hant" => names!("Traditional Chinese","Chinois traditionnel","Chino tradicional","Китайский (традиционный)","繁体中文"),
        "japanese" | "ja" => names!("Japanese","Japonais","Japonés","Японский","日语"),
        "koreana" | "korean" | "ko" => names!("Korean","Coréen","Coreano","Корейский","韩语"),
        "polish" | "pl" => names!("Polish","Polonais","Polaco","Польский","波兰语"),
        "dutch" | "nl" => names!("Dutch","Néerlandais","Neerlandés","Нидерландский","荷兰语"),
        "danish" | "da" => names!("Danish","Danois","Danés","Датский","丹麦语"),
        "swedish" | "sv" => names!("Swedish","Suédois","Sueco","Шведский","瑞典语"),
        "norwegian" | "no" => names!("Norwegian","Norvégien","Noruego","Норвежский","挪威语"),
        "finnish" | "fi" => names!("Finnish","Finnois","Finés","Финский","芬兰语"),
        "czech" | "cs" => names!("Czech","Tchèque","Checo","Чешский","捷克语"),
        "hungarian" | "hu" => names!("Hungarian","Hongrois","Húngaro","Венгерский","匈牙利语"),
        "romanian" | "ro" => names!("Romanian","Roumain","Rumano","Румынский","罗马尼亚语"),
        "bulgarian" | "bg" => names!("Bulgarian","Bulgare","Búlgaro","Болгарский","保加利亚语"),
        "greek" | "el" => names!("Greek","Grec","Griego","Греческий","希腊语"),
        "turkish" | "tr" => names!("Turkish","Turc","Turco","Турецкий","土耳其语"),
        "arabic" | "ar" => names!("Arabic","Arabe","Árabe","Арабский","阿拉伯语"),
        "thai" | "th" => names!("Thai","Thaï","Tailandés","Тайский","泰语"),
        "indonesian" | "id" => names!("Indonesian","Indonésien","Indonesio","Индонезийский","印度尼西亚语"),
        "vietnamese" | "vi" => names!("Vietnamese","Vietnamien","Vietnamita","Вьетнамский","越南语"),
        "ukrainian" | "uk" => names!("Ukrainian","Ukrainien","Ucraniano","Украинский","乌克兰语"),
        "turkmen" | "tk" => names!("Turkmen","Turkmène","Turcomano","Туркменский","土库曼语"),
        "urdu" | "ur" => names!("Urdu","Ourdou","Urdu","Урду","乌尔都语"),
        "uyghur" | "uighur" | "ug" => names!("Uyghur","Ouïghour","Uigur","Уйгурский","维吾尔语"),
        "uzbek" | "uz" => names!("Uzbek","Ouzbek","Uzbeko","Узбекский","乌兹别克语"),
        "valencian" => names!("Valencian","Valencien","Valenciano","Валенсийский","瓦伦西亚语"),
        "welsh" | "cy" => names!("Welsh","Gallois","Galés","Валлийский","威尔士语"),
        "wolof" | "wo" => names!("Wolof","Wolof","Wolof","Волоф","沃洛夫语"),
        "xhosa" | "xh" => names!("Xhosa","Xhosa","Xhosa","Коса","科萨语"),
        "yoruba" | "yo" => names!("Yoruba","Yoruba","Yoruba","Йоруба","约鲁巴语"),
        "zulu" | "zu" => names!("Zulu","Zoulou","Zulú","Зулу","祖鲁语"),
        "afrikaans" => fallback!("Afrikaans","南非荷兰语"),
        "albanian" => fallback!("Albanian","阿尔巴尼亚语"),
        "amharic" => fallback!("Amharic","阿姆哈拉语"),
        "armenian" => fallback!("Armenian","亚美尼亚语"),
        "assamese" => fallback!("Assamese","阿萨姆语"),
        "azerbaijani" => fallback!("Azerbaijani","阿塞拜疆语"),
        "basque" => fallback!("Basque","巴斯克语"),
        "belarusian" => fallback!("Belarusian","白俄罗斯语"),
        "bengali" | "bangla" => fallback!("Bengali","孟加拉语"),
        "bosnian" => fallback!("Bosnian","波斯尼亚语"),
        "breton" => fallback!("Breton","布列塔尼语"),
        "burmese" => fallback!("Burmese","缅甸语"),
        "catalan" => fallback!("Catalan","加泰罗尼亚语"),
        "croatian" => fallback!("Croatian","克罗地亚语"),
        "esperanto" => fallback!("Esperanto","世界语"),
        "estonian" => fallback!("Estonian","爱沙尼亚语"),
        "filipino" => fallback!("Filipino","菲律宾语"),
        "galician" => fallback!("Galician","加利西亚语"),
        "georgian" => fallback!("Georgian","格鲁吉亚语"),
        "gujarati" => fallback!("Gujarati","古吉拉特语"),
        "hausa" => fallback!("Hausa","豪萨语"),
        "hebrew" => names!("Hebrew","Hébreu","Hebreo","Иврит","希伯来语"),
        "hindi" => names!("Hindi","Hindi","Hindi","Хинди","印地语"),
        "icelandic" => fallback!("Icelandic","冰岛语"),
        "igbo" => fallback!("Igbo","伊博语"),
        "irish" => fallback!("Irish","爱尔兰语"),
        "javanese" => fallback!("Javanese","爪哇语"),
        "kannada" => fallback!("Kannada","卡纳达语"),
        "kazakh" => fallback!("Kazakh","哈萨克语"),
        "khmer" => fallback!("Khmer","高棉语"),
        "kinyarwanda" => fallback!("Kinyarwanda","卢旺达语"),
        "kyrgyz" | "kirghiz" => fallback!("Kyrgyz","吉尔吉斯语"),
        "kurdish" => fallback!("Kurdish","库尔德语"),
        "lao" => fallback!("Lao","老挝语"),
        "latvian" => fallback!("Latvian","拉脱维亚语"),
        "lithuanian" => fallback!("Lithuanian","立陶宛语"),
        "luxembourgish" => fallback!("Luxembourgish","卢森堡语"),
        "macedonian" => fallback!("Macedonian","马其顿语"),
        "malay" => fallback!("Malay","马来语"),
        "malayalam" => fallback!("Malayalam","马拉雅拉姆语"),
        "maltese" => fallback!("Maltese","马耳他语"),
        "maori" => fallback!("Māori","毛利语"),
        "marathi" => fallback!("Marathi","马拉地语"),
        "mongolian" => fallback!("Mongolian","蒙古语"),
        "nepali" => fallback!("Nepali","尼泊尔语"),
        "odia" | "oriya" => fallback!("Odia","奥里亚语"),
        "pashto" => fallback!("Pashto","普什图语"),
        "persian" | "farsi" => fallback!("Persian","波斯语"),
        "punjabi" => fallback!("Punjabi","旁遮普语"),
        "romansh" => fallback!("Romansh","罗曼什语"),
        "samoan" => fallback!("Samoan","萨摩亚语"),
        "sanskrit" => fallback!("Sanskrit","梵语"),
        "scots" => fallback!("Scots","低地苏格兰语"),
        "scottishgaelic" | "scottish gaelic" => fallback!("Scottish Gaelic","苏格兰盖尔语"),
        "serbian" => fallback!("Serbian","塞尔维亚语"),
        "shona" => fallback!("Shona","绍纳语"),
        "sindhi" => fallback!("Sindhi","信德语"),
        "sinhala" | "sinhalese" => fallback!("Sinhala","僧伽罗语"),
        "slovak" => fallback!("Slovak","斯洛伐克语"),
        "slovenian" => fallback!("Slovenian","斯洛文尼亚语"),
        "somali" => fallback!("Somali","索马里语"),
        "swahili" => fallback!("Swahili","斯瓦希里语"),
        "tagalog" => fallback!("Tagalog","他加禄语"),
        "tajik" => fallback!("Tajik","塔吉克语"),
        "tamil" => fallback!("Tamil","泰米尔语"),
        "tatar" => fallback!("Tatar","鞑靼语"),
        "telugu" => fallback!("Telugu","泰卢固语"),
        "tibetan" => fallback!("Tibetan","藏语"),
        "yiddish" => fallback!("Yiddish","意第绪语"),
        _ => return unknown_name(lang,raw),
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
}
