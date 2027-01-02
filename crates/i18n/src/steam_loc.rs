//! Steam localization from installed bundles, without executing JavaScript.
//! A small, verified offline catalog covers core RE-5 UI labels. OnceLock
//! caches each language for the process lifetime; restart after path changes.

use crate::{Lang, language};
use std::{collections::HashMap, env, fs, io::Read, path::{Path, PathBuf}, sync::OnceLock};

type Catalog = HashMap<String, String>;
const DOMAINS: [&str; 4] = ["shared", "steamui", "friendsui", "steampops"];
const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;

fn directory_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = env::var_os("AURORA_STEAMUI_LOC_DIR").filter(|p| !p.is_empty()) {
        paths.push(path.into());
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = env::var_os("HOME") {
            paths.push(PathBuf::from(home).join(".local/share/Steam/steamui/localization"));
        }
        paths.push("/var/home/armada/.local/share/Steam/steamui/localization".into());
    }
    #[cfg(windows)]
    {
        if let Some(program_files) = env::var_os("ProgramFiles(x86)") {
            paths.push(PathBuf::from(program_files).join(r"Steam\steamui\localization"));
        }
        paths.push(r"D:\Aurora-Tools\steamui-snapshot\localization".into());
    }
    paths
}

fn bundle_path(dir: &Path, domain: &str, language: &str) -> PathBuf {
    dir.join(format!("{domain}_{language}-json.js"))
}

fn choose_directory(paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    paths.into_iter().find(|dir| dir.is_dir() && Lang::ALL.into_iter().any(|lang| {
        DOMAINS.iter().any(|domain| bundle_path(dir, domain, lang.steam_name()).is_file())
    }))
}

fn read_bundle(path: &Path) -> Option<Catalog> {
    if !fs::metadata(path).ok()?.is_file() { return None; }
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BUNDLE_BYTES { return None; }
    let mut source = String::new();
    file.take(MAX_BUNDLE_BYTES + 1).read_to_string(&mut source).ok()?;
    if source.len() as u64 > MAX_BUNDLE_BYTES { return None; }
    parse_bundle(&source)
}

fn load_catalog(dir: Option<&Path>, lang: Lang, sc_variant: bool) -> Catalog {
    let mut merged = Catalog::new();
    let Some(dir) = dir else { return merged; };
    let mut merge = |language: &str, domains: &[&str]| {
        for domain in domains {
            if let Some(values) = read_bundle(&bundle_path(dir, domain, language)) {
                merged.extend(values);
            }
        }
    };
    merge("english", &DOMAINS[..3]);
    if lang == Lang::English {
        merge("english", &DOMAINS[3..]);
    } else {
        merge(lang.steam_name(), &DOMAINS);
    }
    // Steam China is a separate locale variant, not ordinary schinese.
    // Opt in to those final overlay files with
    // AURORA_STEAMUI_LOC_VARIANT=sc_schinese.
    if lang == Lang::SimplifiedChinese && sc_variant {
        merge("sc_schinese", &DOMAINS);
    }
    merged
}

fn catalog(lang: Lang) -> &'static Catalog {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    static CHINA: OnceLock<bool> = OnceLock::new();
    static TABLES: [OnceLock<Catalog>; 5] = [const { OnceLock::new() }; 5];
    TABLES[lang as usize].get_or_init(|| {
        let dir = DIR.get_or_init(|| choose_directory(directory_candidates()));
        let sc = *CHINA.get_or_init(|| env::var("AURORA_STEAMUI_LOC_VARIANT").as_deref() == Ok("sc_schinese"));
        load_catalog(dir.as_deref(), lang, sc)
    })
}

/// Decode the static JS string (including template literals and hex escapes)
/// first, then parse its flat JSON object. Never evaluate code/interpolation.
fn parse_bundle(source: &str) -> Option<Catalog> {
    if let Some((_, after)) = source.split_once("JSON.parse(") {
        let mut cursor = Cursor::new(after);
        cursor.space();
        let text = cursor.string(true)?;
        cursor.space();
        cursor.take(b')')?;
        return parse_object(&text, false);
    }
    let source = source.trim_start_matches('\u{feff}').trim_start();
    if source.starts_with('{') {
        return parse_object(source, true);
    }
    if let Some((_, after)) = source.split_once(".exports") {
        let mut cursor = Cursor::new(after);
        cursor.space();
        cursor.take(b'=')?;
        cursor.space();
        return parse_object(cursor.rest(), true);
    }
    None
}

struct Cursor<'a> { source: &'a str, at: usize }
impl<'a> Cursor<'a> {
    fn new(source: &'a str) -> Self { Self { source, at: 0 } }
    fn rest(&self) -> &'a str { &self.source[self.at..] }
    fn peek(&self) -> Option<u8> { self.source.as_bytes().get(self.at).copied() }
    fn next(&mut self) -> Option<u8> { let b = self.peek()?; self.at += 1; Some(b) }
    fn take(&mut self, expected: u8) -> Option<()> {
        if self.next()? == expected { Some(()) } else { None }
    }
    fn space(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) { self.at += 1; }
    }
    fn hex(&mut self, count: usize) -> Option<u32> {
        let mut n = 0;
        for _ in 0..count { n = n * 16 + char::from(self.next()?).to_digit(16)?; }
        Some(n)
    }
    fn string(&mut self, javascript: bool) -> Option<String> {
        let quote = self.next()?;
        if quote != b'"' && !(javascript && matches!(quote, b'\'' | b'\x60')) { return None; }
        let mut out = String::new();
        let mut start = self.at;
        loop {
            let b = self.next()?;
            if b == quote {
                out.push_str(&self.source[start..self.at - 1]);
                return Some(out);
            }
            if quote == b'\x60' && b == b'$' && self.peek() == Some(b'{') { return None; }
            if b < 0x20 && !(javascript && quote == b'\x60' && matches!(b,b'\n'|b'\r'|b'\t')) { return None; }
            if b != b'\\' { continue; }
            out.push_str(&self.source[start..self.at - 1]);
            match self.next()? {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'\'' if javascript => out.push('\''),
                b'\x60' if javascript => out.push('\x60'),
                b'$' if javascript => out.push('$'),
                b'b' => out.push('\u{8}'),
                b'f' => out.push('\u{c}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'v' if javascript => out.push('\u{b}'),
                b'0' if javascript && !self.peek().is_some_and(|b| b.is_ascii_digit()) => out.push('\0'),
                b'\n' if javascript => {},
                b'\r' if javascript => { if self.peek() == Some(b'\n') { self.at += 1; } },
                b'x' if javascript => out.push(char::from_u32(self.hex(2)?)?),
                b'u' => {
                    let mut scalar = self.hex(4)?;
                    if (0xd800..=0xdbff).contains(&scalar) {
                        self.take(b'\\')?;
                        self.take(b'u')?;
                        let low = self.hex(4)?;
                        if !(0xdc00..=0xdfff).contains(&low) { return None; }
                        scalar = 0x10000 + ((scalar - 0xd800) << 10) + low - 0xdc00;
                    }
                    out.push(char::from_u32(scalar)?);
                }
                _ => return None,
            }
            start = self.at;
        }
    }
}

fn parse_object(source: &str, javascript: bool) -> Option<Catalog> {
    let mut cursor = Cursor::new(source);
    cursor.space();
    cursor.take(b'{')?;
    let mut out = Catalog::new();
    loop {
        cursor.space();
        if cursor.peek() == Some(b'}') {
            cursor.at += 1;
            if !javascript && !cursor.rest().trim().is_empty() { return None; }
            return Some(out);
        }
        let key = cursor.string(javascript)?;
        cursor.space();
        cursor.take(b':')?;
        cursor.space();
        let val = if matches!(cursor.peek(), Some(b'"' | b'\'' | b'\x60')) {
            cursor.string(javascript)?
        } else {
            let start = cursor.at;
            while cursor.peek().is_some_and(|b| matches!(b,b'0'..=b'9'|b'.'|b'-'|b'+'|b'e'|b'E')) {
                cursor.at += 1;
            }
            let raw = &cursor.source[start..cursor.at];
            raw.parse::<f64>().ok().filter(|n| n.is_finite())?;
            raw.to_owned()
        };
        out.insert(key.strip_prefix('#').unwrap_or(&key).to_owned(), val);
        cursor.space();
        match cursor.peek()? {
            b',' => { cursor.at += 1; }
            b'}' => {},
            _ => return None,
        }
    }
}

fn token_key(token: &str) -> &str { token.strip_prefix('#').unwrap_or(token) }

fn offline(lang: Lang, key: &str) -> Option<&'static str> {
    let index = match lang {
        Lang::English => 0, Lang::SimplifiedChinese => 1, Lang::Russian => 2,
        Lang::French => 3, Lang::Spanish => 4,
    };
    [OFFLINE, GAME_MODE_FALLBACKS].into_iter().find_map(|table| {
        table.binary_search_by_key(&key, |(key, _)| *key).ok().map(|i| table[i].1[index])
    })
}

fn lookup<'a>(values: &'a Catalog, lang: Lang, token: &str) -> Option<&'a str> {
    let key = token_key(token);
    values.get(key).map(String::as_str).or_else(|| offline(lang, key))
}

fn resolve(values: &Catalog, lang: Lang, token: &str, fallback: &str) -> String {
    lookup(values, lang, token).unwrap_or(fallback).to_owned()
}

/// Resolve a Steam #Token in the current locale. Unknown tokens stay visible.
pub fn steam_loc(token: &str) -> String { steam_loc_or(token, token) }

/// Resolve a token; if unknown, return the caller's fallback unchanged.
pub fn steam_loc_or(token: &str, fallback: &str) -> String {
    steam_loc_for_lang(language(), token, fallback)
}

/// Resolve a token in an explicit locale without changing global language.
pub fn steam_loc_for_lang(lang: Lang, token: &str, fallback: &str) -> String {
    resolve(catalog(lang), lang, token, fallback)
}

/// Apply Unicode uppercase after lookup, matching CSS text-transform.
pub fn steam_loc_upper(token: &str, fallback: &str) -> String {
    steam_loc_or(token, fallback).to_uppercase()
}

fn interpolate(template: &str, args: &[&str]) -> String {
    let mut result = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('%') {
        result.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits != 0 && after[digits..].starts_with("$s") {
            if let Some(arg) = after[..digits].parse::<usize>().ok()
                .and_then(|n| n.checked_sub(1)).and_then(|n| args.get(n)) {
                result.push_str(arg);
                rest = &after[digits + 2..];
                continue;
            }
        }
        result.push('%');
        rest = after;
    }
    result.push_str(rest);
    result
}

fn resolve_args(values: &Catalog, lang: Lang, token: &str, fallback: &str, args: &[&str]) -> String {
    let plural = args.first().and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|n| n.is_finite() && n != 1.0);
    let template = if plural && !token.ends_with("_Plural") {
        let variant = format!("{}_Plural", token_key(token));
        lookup(values, lang, &variant).or_else(|| lookup(values, lang, token))
    } else {
        lookup(values, lang, token)
    };
    interpolate(template.unwrap_or(fallback), args)
}

/// Substitute 1-based %N$s placeholders once; if the first argument is a
/// numeric count other than 1, select a known _Plural variant. Missing
/// arguments stay visible. Substituted arguments are never reinterpreted.
pub fn steam_loc_args(token: &str, fallback: &str, args: &[&str]) -> String {
    let lang = language();
    resolve_args(catalog(lang), lang, token, fallback, args)
}

// Aurora labels used only when no installed translation is available.
// Rows sorted by token; columns en, zh-CN, ru, fr, es.
const GAME_MODE_FALLBACKS: &[(&str, [&str; 5])] = &[
    ("ActionButtonLabelMenu", ["Menu", "菜单", "Меню", "Menu", "Menú"]),
    ("AppProperties_Compat_SelectTool", ["Select compatibility tool", "选择兼容性工具", "Выбор средства совместимости", "Choisir l’outil de compatibilité", "Elegir herramienta de compatibilidad"]),
    ("Button_AbortGame", ["Abort Game", "中止游戏", "Прервать игру", "Forcer la fermeture", "Cancelar partida"]),
    ("DisplayStatus_Percent_Fmt", ["%1$s%", "%1$s%", "%1$s %", "%1$s %", "%1$s %"]),
    ("Downloads_DetailedState_Downloading", ["Downloading data", "正在下载数据", "Получение данных", "Réception des données", "Descargando datos"]),
    ("Downloads_DetailedState_Downloading_Complete", ["Data downloaded", "数据下载完毕", "Данные загружены", "Données téléchargées", "Datos descargados"]),
    ("Downloads_DetailedState_Finalizing", ["Finishing up", "即将完成", "Завершение", "Finalisation", "Finalizando"]),
    ("Downloads_DetailedState_Installing", ["Installing files", "正在安装文件", "Установка файлов", "Installation des fichiers", "Instalando archivos"]),
    ("Downloads_DetailedState_Preallocating", ["Reserving storage", "正在预留存储空间", "Подготовка места", "Réservation d’espace disque", "Reservando espacio en disco"]),
    ("Downloads_DetailedState_Starting", ["Starting download", "正在启动下载", "Начало загрузки", "Démarrage du téléchargement", "Iniciando la descarga"]),
    ("Downloads_DetailedState_Validating", ["Validating files", "正在验证文件", "Проверка файлов", "Validation des fichiers", "Validando archivos"]),
    ("Downloads_DetailedState_Verifying", ["Verifying files", "正在验证文件", "Проверка целостности", "Vérification des fichiers", "Verificando archivos"]),
    ("Downloads_DownloadFinished", ["Finished at %1$s", "完成于：%1$s", "Завершено %1$s", "Terminé le %1$s", "Finalizado el %1$s"]),
    ("Downloads_DownloadedBytesInProgress", ["Received %1$s of %2$s", "已下载 %1$s / %2$s", "Получено %1$s из %2$s", "%1$s sur %2$s reçus", "%1$s de %2$s recibidos"]),
    ("Downloads_DownloadedBytesInProgress_Short", ["%1$s / %2$s"; 5]),
    ("Downloads_GoToGame_Tooltip", ["Open game page", "打开游戏页面", "Открыть страницу игры", "Ouvrir la page du jeu", "Abrir página del juego"]),
    ("Downloads_Legend_Disk", ["Disk Usage", "磁盘使用量", "Диск", "Activité disque", "Actividad de disco"]),
    ("Downloads_Legend_Network", ["Network", "网络", "Сеть", "Réseau", "Red"]),
    ("Downloads_Pause_Tooltip", ["Pause download", "暂停下载", "Приостановить загрузку", "Suspendre le téléchargement", "Pausar descarga"]),
    ("Downloads_RemoveAll", ["Clear All", "清除全部", "Очистить список", "Vider la liste", "Vaciar lista"]),
    ("Downloads_State_Paused", ["Paused", "已暂停", "Пауза", "En pause", "En pausa"]),
    ("Downloads_State_UpNext", ["Next", "下一个", "Далее", "À suivre", "Siguiente"]),
    ("Downloads_Stats_PeakRate", ["Peak", "峰值", "Пик", "Pic", "Pico"]),
    ("Downloads_Throttle", ["Rate limit", "下载限速", "Лимит скорости", "Débit maximal", "Límite de velocidad"]),
    ("Downloads_Time_Remaining", ["About %1$s left", "估计剩余时间：%1$s", "Осталось около %1$s", "Encore environ %1$s", "Quedan unos %1$s"]),
    ("Settings_SteamPlay_ShowAll", ["Show all compatibility tools", "显示所有兼容性工具", "Показать все средства совместимости", "Afficher tous les outils de compatibilité", "Ver todas las herramientas de compatibilidad"]),
    ("Settings_SteamPlay_SteamPlay", ["Steam Play"; 5]),
];

// Small snapshot-verified fallback, sorted by token; columns en, zh-CN, ru, fr, es.
// JS hexadecimal escapes and template wrappers decoded to rendered Unicode.
const OFFLINE: &[(&str, [&str; 5])] = &[
    ("ActionButtonLabelBack", ["Back", "返回", "Назад", "Retour", "Atrás"]),
    ("ActionButtonLabelContextMenu", ["Options", "选项", "Опции", "Options", "Opciones"]),
    ("AppActivity_EventType_GameUpdate", ["Game Update", "游戏更新", "Обновление игры", "Mise à jour du jeu", "Actualización del juego"]),
    ("AppActivity_PostedScreenshot", [" shared a screenshot", " 分享了 1 张截图", " делится скриншотом", " a partagé une capture d'écran\u{a0}", " ha compartido una captura de pantalla"]),
    ("AppActivity_PostedVideo", [" shared a video", " 分享了 1 个视频", " делится видео", " a partagé une vidéo\u{a0}", " ha compartido un vídeo"]),
    ("AppDetails_FriendsInGameNow", ["%1$s friend is playing right now", "%1$s 位好友正在玩", "Друзей, играющих прямо сейчас: %1$s", "%1$s contact y joue en ce moment", "%1$s amigo está jugando a él ahora"]),
    ("AppDetails_FriendsInGameNow_Plural", ["%1$s friends are playing right now", "%1$s 位好友正在玩", "Друзей, играющих прямо сейчас: %1$s", "%1$s contacts y jouent en ce moment", "%1$s amigos están jugando a él ahora"]),
    ("AppDetails_FriendsPlayedRecently", ["%1$s friend has played recently", "%1$s 位好友最近玩过", "Друзей, игравших недавно: %1$s", "%1$s contact y a joué récemment", "%1$s amigo ha jugado a él recientemente"]),
    ("AppDetails_FriendsPlayedRecently_Plural", ["%1$s friends have played recently", "%1$s 位好友最近玩过", "Друзей, игравших недавно: %1$s", "%1$s contacts y ont joué récemment", "%1$s\u{a0}amigos han jugado recientemente"]),
    ("AppDetails_SectionTitle_Achievements", ["Achievements", "成就", "Достижения", "Succès", "Logros"]),
    ("AppDetails_SectionTitle_Activity", ["Activity", "动态", "Активность", "Activité", "Actividad"]),
    ("AppDetails_SectionTitle_CloudStatus", ["Cloud Status", "云状态", "Облачные сохранения", "État du cloud", "Estado en Cloud"]),
    ("AppDetails_SectionTitle_LastPlayed", ["Last Played", "最后运行日期", "Последний запуск", "Dernière utilisation", "Última sesión"]),
    ("AppDetails_SectionTitle_PlayTime", ["Play Time", "游戏时间", "Вы играли", "Temps de jeu", "Tiempo de juego"]),
    ("AppDetails_Tab_Activity", ["Activity", "活动", "Активность", "Activité", "Actividad"]),
    ("AppDetails_Tab_Community", ["Community", "社区", "Сообщество", "Communauté", "Comunidad"]),
    ("AppDetails_Tab_GameInfo", ["Game Info", "游戏信息", "Об игре", "Informations sur le jeu", "Información sobre el juego"]),
    ("AppDetails_Tab_YourStuff", ["Your stuff", "您的内容", "Личное", "Contenu perso", "Tus cosas"]),
    ("AppHub_Nav_All", ["All", "全部", "Все", "Toutes", "Todo"]),
    ("AppType_4", ["Tools", "工具", "Инструменты", "Outils", "Herramientas"]),
    ("Button_Cancel", ["Cancel", "取消", "Отмена", "Annuler", "Cancelar"]),
    ("Button_Manage", ["Manage", "管理", "Управление", "Gérer", "Administrar"]),
    ("Button_Update", ["Update", "更新", "Обновить", "Mettre à jour", "Actualizar"]),
    ("ChatFilterType_AllowProfanity", ["Allow strong profanity, but filter slurs", "允许脏话，但过滤侮辱性文字", "Показывать ругательства, но скрывать оскорбления", "Autoriser les obscénités, mais filtrer les insultes", "Permitir las palabrotas, pero ocultar los insultos"]),
    ("ChatFilterType_Disabled", ["Do not filter strong profanity or slurs", "不要过滤脏话或侮辱性文字", "Показывать ругательства и оскорбления", "Ne filtrer ni les obscénités ni les insultes", "No ocultar ni palabrotas ni insultos"]),
    ("ChatFilterType_Enabled", ["Filter strong profanity and slurs with \"♥♥♥\" or \"***\"", "以“♥♥♥”或“***”过滤脏话和侮辱性文字", "Заменять ругательства и оскорбления на «♥♥♥» или «***»", "Filtre les obscénités et insultes avec «\u{a0}♥♥♥\u{a0}» ou «\u{a0}***\u{a0}».", "Ocultar las palabrotas y los insultos con «♥♥♥» o «***»"]),
    ("Clear", ["Clear", "清除", "Очистить", "Effacer", "Borrar"]),
    ("DisplayStatus_DownloadFailed", ["Download Failed", "下载失败", "Ошибка загрузки", "Échec du téléchargement", "Error en la descarga"]),
    ("Downloads_AutoUpdates_Enabled", ["Auto-updates enabled", "已启用自动更新", "Автообновления включены", "Mises à jour automatiques activées", "Actualizaciones automáticas activadas"]),
    ("Downloads_ChangeDevice", ["Change Device", "更改设备", "Сменить устройство", "Changer de périphérique", "Cambiar dispositivo"]),
    ("Downloads_ManageDownloadsFor", ["MANAGING DOWNLOADS FOR", "管理下载对象：", "УПРАВЛЕНИЕ ЗАГРУЗКАМИ:", "GESTION DES TÉLÉCHARGEMENTS POUR", "ADMINISTRANDO DESCARGAS PARA"]),
    ("Downloads_MoveToTop_Tooltip", ["Download now", "立即下载", "Загрузить", "Télécharger maintenant", "Descargar ahora"]),
    ("Downloads_NoTransfers", ["There are no downloads in the queue", "队列中无下载", "В очереди нет загрузок", "Il n'y a aucun téléchargement dans la file d'attente", "No hay descargas en cola"]),
    ("Downloads_RemoveFromQueue_Tooltip", ["Remove from Queue", "从队列中移除", "Убрать из очереди", "Supprimer de la file d'attente", "Quitar de la cola"]),
    ("Downloads_Resume_Tooltip", ["Resume download", "继续下载", "Продолжить загрузку", "Reprendre le téléchargement", "Continuar descarga"]),
    ("Downloads_Section_Completed", ["Completed", "已完成", "Завершено", "Terminé", "Completadas"]),
    ("Downloads_Section_Current", ["Up Next", "即将进行", "Далее", "À suivre", "A continuación"]),
    ("Downloads_Section_NotQueued", ["Unscheduled", "未安排", "Не запланировано", "Non programmé", "No programadas"]),
    ("Downloads_Section_Scheduled", ["Scheduled", "已安排", "Запланировано", "Programmé", "Programadas"]),
    ("Downloads_State_UpdatesDiabled", ["Auto-updates disabled", "已禁用自动更新", "Автообновления выключены", "Mises à jour automatiques désactivées", "Actualizaciones automáticas desactivadas"]),
    ("Downloads_ThisDevice", ["This Device", "此设备", "Это устройство", "ce périphérique", "este dispositivo"]),
    ("EventCalendar_GameSource_inLibrary", ["In Library", "在库中", "В библиотеке", "Dans votre bibliothèque", "En la biblioteca"]),
    ("EventCalendar_GameSource_library", ["Library", "库", "Библиотека", "Bibliothèque", "Biblioteca"]),
    ("FamilyGroup_GameAvailable", ["From your Steam Family library", "来自您的 Steam 家庭库", "Из библиотеки вашей семейной группы", "De votre bibliothèque familiale Steam", "De la biblioteca de tu grupo familiar de Steam"]),
    ("GameAction_Install", ["Install", "安装", "Установить", "Installer", "Instalar"]),
    ("GameAction_Manage", ["Manage", "管理", "Управление", "Gérer", "Administrar"]),
    ("GameAction_Play", ["Play", "开始游戏", "Играть", "Jouer", "Jugar"]),
    ("GamepadHome_GoToStore", ["View more in the Store", "在商店中查看更多内容", "Ещё в магазине", "En voir + dans le magasin", "Ver más en la tienda"]),
    ("Generic_ViewInLibrary", ["View in Library", "在库中查看", "Показать в библиотеке", "Voir dans la bibliothèque", "Ver en la biblioteca"]),
    ("Key_Backspace", ["Backspace", "Backspace", "Backspace", "Retour arr.", "Retroceso"]),
    ("Key_Caps", ["Caps", "Caps", "Caps", "Verr.", "Mayús"]),
    ("Key_Delete", ["Delete", "Delete", "Delete", "Suppr", "Supr"]),
    ("Key_Enter", ["Enter", "Enter", "Enter", "Entrée", "Intro"]),
    ("Key_Escape", ["Esc", "Esc", "Esc", "Échap", "Esc"]),
    ("Key_Paste", ["Paste", "粘贴", "Вставить", "Coller", "Pegar"]),
    ("Key_Shift", ["Shift", "Shift", "Shift", "Maj", "Mayús"]),
    ("Key_Space", ["Space", "空格键", "Пробел", "Espace", "Espacio"]),
    ("Key_Tab", ["Tab", "Tab", "Tab", "Tab", "Tab"]),
    ("LibraryTab_AllGames", ["All Games", "所有游戏", "Все игры", "Tous vos jeux", "Todos los juegos"]),
    ("LibraryTab_Collections", ["Collections", "合集", "Коллекции", "Collections", "Colecciones"]),
    ("LibraryTab_Favorites", ["Favorites", "收藏", "Избранное", "Favoris", "Favoritos"]),
    ("LibraryTab_Installed", ["Installed", "已安装", "Установлено", "Installés", "Instalados"]),
    ("LibraryTab_NonSteam", ["Non-Steam", "非 Steam", "Сторонние", "Non Steam", "Fuera de Steam"]),
    ("LibraryTab_RemotePlay", ["Great For Remote Play", "超适合远程畅玩", "Отлично с Remote Play", "Parfaits pour Steam Remote Play", "Perfectos para Remote Play"]),
    ("LibraryTab_Soundtracks", ["Soundtracks", "原声音轨", "Cаундтреки", "Bandes-son", "Bandas sonoras"]),
    ("LibraryTab_SteamOSCompatibleGames", ["SteamOS Compatible", "兼容 SteamOS", "Поддерживаются на SteamOS", "Compatible avec SteamOS", "Compatibles con SteamOS"]),
    ("Library_FilteredBy_None", ["Filter", "筛选条件", "Фильтровать", "Filtre", "Filtrar"]),
    ("Library_SortCollectionBy", ["Sort By", "排序方式：", "Сортировка", "Trier par", "Ordenar por"]),
    ("MainTabsDownload", ["Downloads", "下载", "Загрузки", "Téléchargements", "Descargas"]),
    ("MainTabsMedia", ["Media", "媒体", "Медиа", "Médias", "Multimedia"]),
    ("MediaManager_AppFilterChange_Footer", ["Change Game", "更改游戏", "Изменить игру", "Changer de jeu", "Cambiar juego"]),
    ("MediaManager_AppFilter_Footer", ["Select Game", "选择游戏", "Выбрать игру", "Sélectionner le jeu", "Seleccionar juego"]),
    ("MediaManager_FilterModal_Footer", ["Filter", "筛选", "Фильтровать", "Filtrer", "Filtrar"]),
    ("Menu_FriendsChat", ["Friends & Chat", "好友与聊天", "Друзья и чат", "Contacts et chat", "Amigos y chat"]),
    ("Menu_Home", ["Home", "主页", "Главная страница", "Accueil", "Página principal"]),
    ("Menu_Settings", ["Settings", "设置", "Настройки", "Paramètres", "Parámetros"]),
    ("Playtime_TwoWeeks_Minutes", ["%1$s mins played recently", "最近游戏时间：%1$s 分钟", "%1$s мин. за последнее время", "A joué %1$s minutes récemment", "Durante %1$s\u{a0}min"]),
    ("SearchPlaceholder", ["Search for games or profiles...", "搜索游戏或个人资料……", "Поиск по играм или профилям...", "Rechercher des jeux ou des profils…", "Buscar juegos o perfiles..."]),
    ("ServerBrowser_Friends", ["Friends", "好友", "Друзья", "Contacts", "Amigos"]),
    ("Settings_InGame_ChatFiltering", ["Chat Filtering", "聊天过滤", "Фильтрация чата", "Filtre de chat", "Filtrado de chat"]),
    ("StartPage_Library", ["Library", "库", "Библиотека", "Bibliothèque", "Biblioteca"]),
    ("StartPage_Store", ["Store", "商店", "Магазин", "Magasin", "Tienda"]),
    ("StoreLink_Label", ["Store", "商店", "Магазин", "Magasin", "Tienda"]),
    ("Tooltip_FriendRequest", ["%1$s incoming request", "收到 %1$s 个请求", "Входящих запросов: %1$s", "%1$s nouvelle demande", "%1$s solicitud entrante"]),
    ("Tooltip_FriendRequest_Plural", ["%1$s incoming requests", "收到 %1$s 个请求", "Входящих запросов: %1$s", "%1$s nouvelles demandes", "%1$s solicitudes entrantes"]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!("aurora-steam-loc-{}-{}", std::process::id(), ID.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn bundle(&self, domain: &str, lang: &str, text: &str) {
            fs::write(bundle_path(&self.0, domain, lang), text).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn parse_real_bundle_shapes_and_escapes() {
        let data = parse_bundle(r#"e.exports=JSON.parse('{"Key":"\\uD83D\\uDE00","A":"l\'ami","B":"line\\nnext","C":"\\\"quoted\\\""}')"#).unwrap();
        assert_eq!(data["Key"], "😀");
        assert_eq!(data["A"], "l'ami");
        assert_eq!(data["B"], "line\nnext");
        assert_eq!(data["C"], "\"quoted\"");
        let source = format!("e.exports=JSON.parse({q}{{\"X\":\"Succ\\xE8s\",\"Y\":\"Steam\\xA0Remote\"}}{q})", q = '\x60');
        let data = parse_bundle(&source).unwrap();
        assert_eq!(data["X"], "Succès");
        assert_eq!(data["Y"], "Steam\u{a0}Remote");
        assert_eq!(parse_bundle(r#"e.exports=JSON.parse("{\"K\":\"value\"}")"#).unwrap()["K"], "value");
        assert_eq!(parse_bundle(r#"e.exports={"K":"\u4e2d","Number":42};"#).unwrap()["K"], "中");
        let dynamic = format!("JSON.parse({q}{{\"K\":\"{d}{{secret}}\"}}{q})", q = '\x60', d='$');
        assert!(parse_bundle(&dynamic).is_none());
        assert!(parse_bundle(r#"{"Broken":"\uD800"}"#).is_none());
    }

    #[test]
    fn four_layer_merge_and_explicit_sc_variant() {
        let d = Fixture::new();
        d.bundle("shared","english",r#"{"Key":"shared","EnglishOnly":"base","BaseOrder":"shared"}"#);
        d.bundle("steamui","english",r#"{"Key":"steamui","BaseOrder":"steamui"}"#);
        d.bundle("friendsui","english",r#"{"Key":"friendsui","BaseOrder":"friendsui"}"#);
        d.bundle("steampops","english",r#"{"BaseOrder":"pops","EnglishPopsOnly":"not in non-English base"}"#);
        d.bundle("shared","schinese",r#"{"Key":"shared zh","Shared":"local"}"#);
        d.bundle("steamui","schinese",r#"{"Key":"steamui zh","ThroughSteam":"steam"}"#);
        d.bundle("friendsui","schinese",r#"{"Key":"friends zh","ThroughSteam":"friends"}"#);
        d.bundle("steampops","schinese",r#"{"Key":"pops zh"}"#);
        d.bundle("steamui","sc_schinese",r#"{"Key":"SC"}"#);
        let zh = load_catalog(Some(&d.0), Lang::SimplifiedChinese, false);
        assert_eq!(zh["Key"], "pops zh");
        assert_eq!(zh["Shared"], "local");
        assert_eq!(zh["ThroughSteam"], "friends");
        assert_eq!(zh["EnglishOnly"], "base");
        assert_eq!(zh["BaseOrder"], "friendsui");
        assert!(!zh.contains_key("EnglishPopsOnly"));
        assert_eq!(load_catalog(Some(&d.0), Lang::SimplifiedChinese, true)["Key"], "SC");
        assert_eq!(load_catalog(Some(&d.0), Lang::English, false)["BaseOrder"], "pops");
        assert_eq!(choose_directory([d.0.join("missing"), d.0.clone()]), Some(d.0.clone()));
    }

    #[test]
    fn exact_offline_labels_across_five_languages_and_uppercase() {
        let map = load_catalog(Some(Path::new("missing/nonexistent/steamui/localization")), Lang::SimplifiedChinese, false);
        assert!(map.is_empty());
        for (lang, exact) in [
            (Lang::English, "SteamOS Compatible"),
            (Lang::SimplifiedChinese, "兼容 SteamOS"),
            (Lang::Russian, "Поддерживаются на SteamOS"),
            (Lang::French, "Compatible avec SteamOS"),
            (Lang::Spanish, "Compatibles con SteamOS"),
        ] {
            assert_eq!(resolve(&map, lang, "#LibraryTab_SteamOSCompatibleGames", "wrong"), exact);
        }
        assert_eq!(resolve(&map, Lang::SimplifiedChinese, "#LibraryTab_SteamOSCompatibleGames", "").to_uppercase(), "兼容 STEAMOS");
        assert_eq!(resolve(&map, Lang::SimplifiedChinese, "#LibraryTab_NonSteam", "").to_uppercase(), "非 STEAM");
        assert_eq!(resolve(&map, Lang::French, "#AppDetails_Tab_Activity", ""), "Activité");
        assert_eq!(resolve(&map, Lang::SimplifiedChinese, "#SearchPlaceholder", ""), "搜索游戏或个人资料……");
        assert_eq!(resolve(&map, Lang::English, "#Unknown", "fallback"), "fallback");
        assert!(OFFLINE.windows(2).all(|row| row[0].0 < row[1].0));
    }

    #[test]
    fn interpolation_and_plural_use_token_templates() {
        let mut map = Catalog::new();
        map.insert("Items".into(), "%1$s item (%2$s)".into());
        map.insert("Items_Plural".into(), "%1$s items (%2$s)".into());
        assert_eq!(resolve_args(&map, Lang::English, "#Items", "", &["1","blue"]), "1 item (blue)");
        assert_eq!(resolve_args(&map, Lang::English, "#Items", "", &["2","%1$s"]), "2 items (%1$s)");
        assert_eq!(resolve_args(&map, Lang::English, "#Items", "", &["0"]), "0 items (%2$s)");
        assert_eq!(resolve_args(&map, Lang::English, "#Missing", "X %2$s", &["1","Y"]), "X Y");
        assert_eq!(resolve_args(&Catalog::new(), Lang::English, "#Tooltip_FriendRequest", "", &["2"]), "2 incoming requests");
    }


    #[test]
    fn game_detail_in_game_now_count_stays_localized_on_missing_bundle_keys() {
        check_game_detail_friend_counts(
            "#AppDetails_FriendsInGameNow",
            "%1$s friend is playing right now",
            "2 friends are playing right now",
            "2 位好友正在玩",
            "2 contacts y jouent en ce moment",
        );
    }

    #[test]
    fn game_detail_recently_played_count_stays_localized_on_missing_bundle_keys() {
        check_game_detail_friend_counts(
            "#AppDetails_FriendsPlayedRecently",
            "%1$s friend has played recently",
            "2 friends have played recently",
            "2 位好友最近玩过",
            "2 contacts y ont joué récemment",
        );
    }

    fn check_game_detail_friend_counts(token: &str, fallback: &str, english: &str, chinese: &str, french: &str) {
        // The two #Token/default pairs are passed by the detail activity painter.
        let base_only = parse_bundle(r#"{"Unrelated":"fixture"}"#).unwrap();
        let singular = fallback.replace("%1$s", "1");
        assert_eq!(resolve_args(&base_only, Lang::English, token, fallback, &["1"]), singular);
        assert_eq!(resolve_args(&base_only, Lang::English, token, fallback, &["2"]), english);
        assert_eq!(resolve_args(&base_only, Lang::SimplifiedChinese, token, fallback, &["2"]), chinese);
        assert_eq!(resolve_args(&base_only, Lang::French, token, fallback, &["2"]), french);
        for lang in Lang::ALL {
            for count in ["1", "2", "21"] {
                let resolved = resolve_args(&base_only, lang, token, fallback, &[count]);
                assert!(resolved.contains(count) && !resolved.contains("%1$s"));
                if lang != Lang::English {
                    assert_ne!(resolved, resolve_args(&base_only, Lang::English, token, fallback, &[count]));
                }
            }
        }
        // Keep installed-token precedence, including explicit plural overrides.
        let plural = format!("{}_Plural", token_key(token));
        let installed = Catalog::from([
            (token_key(token).to_owned(), "fixture singular %1$s".to_owned()),
            (plural, "fixture plural %1$s".to_owned()),
        ]);
        assert_eq!(resolve_args(&installed, Lang::French, token, fallback, &["1"]), "fixture singular 1");
        assert_eq!(resolve_args(&installed, Lang::French, token, fallback, &["2"]), "fixture plural 2");
    }

    #[test]
    fn unknown_parameterized_label_preserves_punctuation_and_does_not_reexpand_args() {
        let fixture = Catalog::new();
        let fallback = "完成：%2$s，剩余 %1$s%，附注 %3$s。";
        let actual = resolve_args(&fixture, Lang::SimplifiedChinese, "#Missing_Label", fallback, &["37", "%1$s"]);
        assert_eq!(actual, "完成：%1$s，剩余 37%，附注 %3$s。");
    }
    #[test]
    fn w107_activity_labels_are_available_to_offline_binary_search() {
        assert!(OFFLINE.windows(2).all(|p| p[0].0 < p[1].0), "unsorted or duplicate token");
        let empty = Catalog::new();
        for (token, en, zh) in [
            ("#AppActivity_EventType_GameUpdate", "Game Update", "游戏更新"),
            ("#AppActivity_PostedScreenshot", " shared a screenshot", " 分享了 1 张截图"),
            ("#AppActivity_PostedVideo", " shared a video", " 分享了 1 个视频"),
        ] {
            assert_eq!(resolve(&empty, Lang::English, token, "missing"), en);
            assert_eq!(resolve(&empty, Lang::SimplifiedChinese, token, "missing"), zh);
            for lang in Lang::ALL {
                let value = lookup(&empty, lang, token).expect("verified offline label");
                assert!(!value.trim().is_empty() && !value.contains('%'));
            }
        }
    }

    #[test]
    fn w105_offline_tokens_resolve_without_disk_catalog() {
        let empty = Catalog::new();
        assert_eq!(resolve_args(&empty, Lang::SimplifiedChinese, "#Playtime_TwoWeeks_Minutes", "%1$s mins played recently", &["115"]), "最近游戏时间：115 分钟");
        assert_eq!(resolve_args(&empty, Lang::SimplifiedChinese, "#Playtime_TwoWeeks_Minutes", "%1$s mins played recently", &["0"]), "最近游戏时间：0 分钟");
        assert_eq!(resolve_args(&empty, Lang::English, "#Playtime_TwoWeeks_Minutes", "fallback", &["115"]), "115 mins played recently");
        assert_eq!(resolve_args(&empty, Lang::Russian, "#Playtime_TwoWeeks_Minutes", "fallback", &["115"]), "115 мин. за последнее время");
        assert_eq!(resolve_args(&empty, Lang::French, "#Playtime_TwoWeeks_Minutes", "fallback", &["115"]), "A joué 115 minutes récemment");
        assert_eq!(resolve_args(&empty, Lang::Spanish, "#Playtime_TwoWeeks_Minutes", "fallback", &["115"]), "Durante 115\u{a0}min");
        for (token, zh, en) in [
            ("#Button_Cancel", "取消", "Cancel"),
            ("#Button_Update", "更新", "Update"),
            ("#DisplayStatus_DownloadFailed", "下载失败", "Download Failed"),
            ("#Downloads_RemoveFromQueue_Tooltip", "从队列中移除", "Remove from Queue"),
            ("#Downloads_Resume_Tooltip", "继续下载", "Resume download"),
            ("#GameAction_Manage", "管理", "Manage"),
            ("#Generic_ViewInLibrary", "在库中查看", "View in Library"),
        ] {
            assert_eq!(resolve(&empty, Lang::SimplifiedChinese, token, "fallback"), zh);
            assert_eq!(resolve(&empty, Lang::English, token, "fallback"), en);
            for lang in Lang::ALL {
                let value = resolve(&empty, lang, token, "fallback");
                assert_ne!(value, "fallback", "{}: {token}", lang.code());
                assert!(!value.starts_with('#'), "{}: {token}", lang.code());
            }
        }
    }

    #[test]
    fn public_api_missing_token_and_cached_lookup() {
        let unknown = "#Aurora_Test_Unknown_Token_874a";
        assert_eq!(steam_loc(unknown), unknown);
        assert_eq!(steam_loc_or(unknown, "fallback"), "fallback");
        assert_eq!(steam_loc_upper(unknown, "\u{517c}\u{5bb9} SteamOS"), "\u{517c}\u{5bb9} STEAMOS");
        assert_eq!(steam_loc_upper(unknown, "\u{975e} Steam"), "\u{975e} STEAM");
        assert_eq!(steam_loc_args(unknown, "%1$s / %2$s", &["One", "Two"]), "One / Two");
        let lang = Lang::French;
        let initial = catalog(lang);
        assert_eq!(steam_loc_for_lang(lang, unknown, "unknown"), "unknown");
        assert!(std::ptr::eq(initial, catalog(lang)));
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(steam_loc_for_lang(lang, "#LibraryTab_AllGames", "All Games"));
        }
        eprintln!("1000 cached public lookups: {:?}", started.elapsed());
    }

    #[test]
    fn re8_downloads_and_compat_tokens_resolve_in_all_five_languages() {
        assert!(GAME_MODE_FALLBACKS.windows(2).all(|rows| rows[0].0 < rows[1].0));
        for (key, labels) in GAME_MODE_FALLBACKS {
            assert!(!OFFLINE.iter().any(|(other, _)| key == other));
            assert!(labels.iter().all(|label| !label.trim().is_empty()));
            let installed = Catalog::from([(key.to_string(), "local translation".to_string())]);
            for lang in Lang::ALL {
                assert_eq!(lookup(&installed, lang, key), Some("local translation"));
            }
        }
        let empty = Catalog::new();
        for (token, en, zh) in [
            ("#Downloads_Legend_Network", "Network", "网络"),
            ("#Downloads_Stats_PeakRate", "Peak", "峰值"),
            ("#Downloads_Legend_Disk", "Disk Usage", "磁盘使用量"),
            ("#Downloads_DetailedState_Downloading", "Downloading data", "正在下载数据"),
            ("#Downloads_DetailedState_Installing", "Installing files", "正在安装文件"),
            ("#Downloads_DetailedState_Validating", "Validating files", "正在验证文件"),
            ("#Downloads_DetailedState_Verifying", "Verifying files", "正在验证文件"),
            ("#Downloads_Pause_Tooltip", "Pause download", "暂停下载"),
            ("#Downloads_RemoveAll", "Clear All", "清除全部"),
            ("#Downloads_State_Paused", "Paused", "已暂停"),
            ("#Downloads_State_UpNext", "Next", "下一个"),
            ("#Button_AbortGame", "Abort Game", "中止游戏"),
            ("#AppProperties_Compat_SelectTool", "Select compatibility tool", "选择兼容性工具"),
            ("#Settings_SteamPlay_ShowAll", "Show all compatibility tools", "显示所有兼容性工具"),
            ("#Settings_SteamPlay_SteamPlay", "Steam Play", "Steam Play"),
        ] {
            assert_eq!(resolve(&empty, Lang::English, token, "missing"), en);
            assert_eq!(resolve(&empty, Lang::SimplifiedChinese, token, "missing"), zh);
            for lang in Lang::ALL {
                assert_ne!(resolve(&empty, lang, token, "missing"), "missing", "{}: {token}", lang.code());
            }
        }
        assert_eq!(
            resolve_args(&empty, Lang::SimplifiedChinese, "#Downloads_DownloadedBytesInProgress", "", &["1.4 MB", "86.9 MB"]),
            "已下载 1.4 MB / 86.9 MB"
        );
        assert_eq!(
            resolve_args(&empty, Lang::SimplifiedChinese, "#Downloads_DownloadedBytesInProgress_Short", "", &["24.4 MB", "86.9 MB"]),
            "24.4 MB / 86.9 MB"
        );
        assert_eq!(
            resolve_args(&empty, Lang::SimplifiedChinese, "#Downloads_Time_Remaining", "", &["3 分钟"]),
            "估计剩余时间：3 分钟"
        );
        assert_eq!(
            resolve_args(&empty, Lang::SimplifiedChinese, "#Downloads_DownloadFinished", "", &["1月6日周三 4:41"]),
            "完成于：1月6日周三 4:41"
        );
        assert_eq!(
            resolve_args(&empty, Lang::English, "#DisplayStatus_Percent_Fmt", "", &["28"]),
            "28%"
        );
    }

    #[test]
    fn w112_mt34_abort_game_exact_five_language_fallback_and_installed_precedence() {
        let cases = [
            (Lang::English, "Abort Game"),
            (Lang::SimplifiedChinese, "中止游戏"),
            (Lang::Russian, "Прервать игру"),
            (Lang::French, "Forcer la fermeture"),
            (Lang::Spanish, "Cancelar partida"),
        ];
        assert_eq!(cases.len(), Lang::ALL.len());
        for lang in Lang::ALL {
            assert_eq!(cases.iter().filter(|case| case.0 == lang).count(), 1);
        }
        for (lang, expected) in cases {
            let empty = load_catalog(None, lang, false);
            assert!(empty.is_empty());

            // Synthetic installed-bundle fixture: parse only, never read a
            // vendor dictionary or alter the process's locale/cache.
            let installed = parse_bundle(r#"{"Button_AbortGame":"fixture installed override"}"#).unwrap();
            let unrelated = parse_bundle(r#"{"Unrelated":"fixture unrelated entry"}"#).unwrap();
            for token in ["#Button_AbortGame", "Button_AbortGame"] {
                assert_eq!(resolve(&empty, lang, token, "missing"), expected);
                assert_eq!(resolve(&unrelated, lang, token, "missing"), expected);
                assert_eq!(resolve(&installed, lang, token, "missing"), "fixture installed override");
            }
        }
    }

    #[test]
    fn w53_chat_filter_tokens_resolve_offline_in_five_languages_and_keep_installed_precedence() {
        assert!(OFFLINE.windows(2).all(|rows| rows[0].0 < rows[1].0));
        let empty = Catalog::new();
        for token in [
            "#Button_Manage",
            "#ChatFilterType_Enabled",
            "#ChatFilterType_AllowProfanity",
            "#ChatFilterType_Disabled",
            "#Settings_InGame_ChatFiltering",
        ] {
            let en = resolve(&empty, Lang::English, token, "missing");
            assert_ne!(en, "missing", "en: {token}");
            assert!(!en.starts_with('#'), "en: {token}");
            let installed = Catalog::from([(token_key(token).to_owned(), "installed override".to_owned())]);
            for lang in Lang::ALL {
                let value = resolve(&empty, lang, token, "missing");
                assert_ne!(value, "missing", "{}: {token}", lang.code());
                assert!(!value.starts_with('#'), "{}: {token}", lang.code());
                if lang != Lang::English {
                    assert_ne!(value, en, "{}: {token} must not fall back to English", lang.code());
                }
                assert_eq!(resolve(&installed, lang, token, "missing"), "installed override");
            }
        }
        assert_eq!(
            resolve(&empty, Lang::SimplifiedChinese, "#ChatFilterType_Enabled", "missing"),
            "以“♥♥♥”或“***”过滤脏话和侮辱性文字"
        );
        assert_eq!(
            resolve(&empty, Lang::SimplifiedChinese, "#ChatFilterType_AllowProfanity", "missing"),
            "允许脏话，但过滤侮辱性文字"
        );
        assert_eq!(
            resolve(&empty, Lang::SimplifiedChinese, "#ChatFilterType_Disabled", "missing"),
            "不要过滤脏话或侮辱性文字"
        );
    }

    #[test]
    #[cfg(windows)]
    fn local_snapshot_parse_when_available() {
        let dir = Path::new(r"D:\Aurora-Tools\steamui-snapshot\localization");
        if !dir.is_dir() { return; }
        for lang in Lang::ALL {
            let started = std::time::Instant::now();
            let loaded = load_catalog(Some(dir), lang, false);
            eprintln!("Steam localization {}: {} entries in {:?}", lang.code(), loaded.len(), started.elapsed());
            assert!(loaded.len() > 1000, "snapshot catalog not parsed");
            for &(key, _) in OFFLINE {
                assert_eq!(loaded.get(key).map(String::as_str), offline(lang, key), "{}: {key}", lang.code());
            }
        }
    }
}
