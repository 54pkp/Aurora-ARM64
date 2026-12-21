//! First M5 Settings journey, derived from the 1fa0506f category and Themes model.
//! Project real host rows; never copy their actions or manufacture settings.

use i18n::t;
use ui::icons;

use super::super::{self as host, Row};
use super::ThemeIntent;

pub(super) const THEME_ENTRY: &str = "appearance-open-themes";
pub(super) const THEME_CRUMB: &str = "subpage-breadcrumb";
pub(super) const SKIN: &str = "appearance-interface-skin";
pub(super) const DEFAULT_THEME: &str = "theme-default";

/// The leading groups follow official Odin 3 shots o-76/o-78..o-82.
/// A divider has neither a Settings page nor a focus target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailEntry {
    Live(usize),
    Unavailable(&'static str, &'static str),
    Divider,
}

use RailEntry::{Divider, Live, Unavailable};

const CAPTURED_PREFIX: &[RailEntry] = &[
    Live(host::SYSTEM),
    Live(host::INTERNET),
    Live(host::STORAGE),
    Live(host::BLUETOOTH),
    Divider,
    Live(host::DISPLAY),
    Live(host::POWER),
    Live(host::AUDIO),
    Live(host::CONTROLLER),
    Live(host::KEYBOARD),
    Live(host::APPEARANCE),
    Live(host::ACCESSIBILITY),
    Live(host::SECURITY),
    Divider,
];

// Still reachable, but the captures do not establish an official order
// for this tail. Keep the original actions and honest unavailable entries.
const REMAINING: &[RailEntry] = &[
    Live(host::GENERAL),
    Live(host::NOTIFICATIONS),
    Live(host::FRIENDS_CHAT),
    Live(host::DOWNLOADS),
    Live(host::CLOUD_READOUT),
    Live(host::FAMILY_READOUT),
    Unavailable("Remote Play", "远程畅玩"),
    Live(host::SETTINGS_HOME),
    Live(host::LIBRARY),
    Live(host::STORE_SETTINGS),
    Live(host::ACCOUNT),
    Live(host::OVERLAY),
    #[cfg(target_os = "linux")]
    Live(host::COMPATIBILITY),
    #[cfg(not(target_os = "linux"))]
    Unavailable("Compatibility", "兼容性"),
    Live(host::INTERFACE),
    Unavailable("Music", "音乐"),
    Unavailable("Broadcast", "直播"),
    Unavailable("Voice", "语音"),
    Live(host::GAME_RECORDING),
];

impl RailEntry {
    pub(crate) fn section(self) -> Option<usize> {
        if let Self::Live(index) = self { Some(index) } else { None }
    }

    /// A read-only rail caption, never a focusable action or a fabricated backend.
    pub(crate) fn unavailable_label(self) -> Option<&'static str> {
        Some(match self {
            Self::Unavailable("Remote Play", _) => t!("Remote Play"),
            Self::Unavailable("Music", _) => t!("Music"),
            Self::Unavailable("Broadcast", _) => t!("Broadcast"),
            Self::Unavailable("Voice", _) => t!("Voice"),
            Self::Unavailable("Compatibility", _) => t!("Compatibility"),
            Self::Unavailable(name, _) => i18n::tr(name),
            _ => return None,
        })
    }

    #[cfg(test)]
    pub(crate) fn unavailable_names(self) -> Option<(&'static str, &'static str)> {
        if let Self::Unavailable(en, zh) = self { Some((en, zh)) } else { None }
    }
}

pub(crate) fn rail_entries() -> impl Iterator<Item = RailEntry> {
    CAPTURED_PREFIX.iter().chain(REMAINING).copied()
}

#[derive(Clone, Copy)]
pub(crate) struct RailSlot {
    pub entry: RailEntry,
    pub top: f32,
    pub height: f32,
}

/// One geometry for drawing, hit registration, focus reveal and scrollbar
/// limits. A group gap consumes only its own height, not a full item slot.
pub(crate) fn layout_rail_rows(
    entries: impl IntoIterator<Item = RailEntry>,
    row_height: f32,
    row_gap: f32,
    divider_height: f32,
) -> (Vec<RailSlot>, f32) {
    let pitch = row_height + row_gap;
    let mut rows = 0;
    let mut dividers = 0;
    let mut slots = Vec::new();
    for entry in entries {
        let top = rows as f32 * pitch + dividers as f32 * divider_height;
        let height = if entry == Divider {
            dividers += 1;
            divider_height
        } else {
            rows += 1;
            row_height
        };
        slots.push(RailSlot { entry, top, height });
    }
    (slots, rows as f32 * pitch + dividers as f32 * divider_height)
}

fn row_key(row: &Row) -> Option<&str> {
    match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => Some(key),
        Row::Info { .. } | Row::StorageBar { .. } | Row::ColorPreview { .. } => None,
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Row::SystemGroupHeading { .. } => None,
    }
}

fn is_theme(row: &Row) -> bool {
    row_key(row).is_some_and(|key| key.starts_with("theme-"))
}

fn navigation_row(key: &str, icon: &'static str, label: String, act: host::Act) -> Row {
    Row::Button {
        key: key.into(),
        icon,
        label,
        danger: false,
        checked: false,
        act,
    }
}

pub(super) fn project(section: usize, themes_open: bool, mut rows: Vec<Row>) -> Vec<Row> {
    // Keep every other category's established rows, in order, with their closures.
    if section != host::APPEARANCE {
        return rows;
    }
    let Some(first) = rows.iter().position(is_theme) else {
        return rows;
    };
    if themes_open {
        rows.retain(is_theme);
        rows.insert(
            0,
            navigation_row(
                THEME_CRUMB,
                icons::PALETTE,
                format!("{}  /  {}", t!("Customization"), t!("Themes")),
                host::Act::Themes(ThemeIntent::Back),
            ),
        );
    } else {
        // At the first real theme row, replace the partition with one actual route.
        rows.retain(|row| !is_theme(row));
        rows.insert(
            first,
            navigation_row(
                THEME_ENTRY,
                icons::PALETTE,
                t!("Themes").into(),
                host::Act::Themes(ThemeIntent::Enter),
            ),
        );
        if let Some(index) = rows.iter().position(|row| row_key(row) == Some(SKIN)) {
            if index != 0 {
                let skin = rows.remove(index);
                rows.insert(0, skin);
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(key: &str) -> Row {
        navigation_row(key, "", key.into(), host::act(|_, _, _| {}))
    }

    fn keys(rows: &[Row]) -> Vec<&str> {
        rows.iter().filter_map(row_key).collect()
    }

    #[test]
    fn official_visual_order_maps_to_each_unchanged_section_once() {
        let all: Vec<_> = rail_entries().collect();
        assert_eq!(&all[..14], &[
            Live(host::SYSTEM), Live(host::INTERNET), Live(host::STORAGE), Live(host::BLUETOOTH),
            Divider, Live(host::DISPLAY), Live(host::POWER), Live(host::AUDIO),
            Live(host::CONTROLLER), Live(host::KEYBOARD), Live(host::APPEARANCE),
            Live(host::ACCESSIBILITY), Live(host::SECURITY), Divider,
        ]);
        assert_eq!(all[14], Live(host::GENERAL));
        let mut by_section: Vec<_> = all.into_iter().filter_map(RailEntry::section).collect();
        assert_eq!(by_section.last(), Some(&host::GAME_RECORDING));
        by_section.sort_unstable();
        assert_eq!(by_section, (0..host::sections().len()).collect::<Vec<_>>());
        let gaps: Vec<_> = rail_entries().filter_map(RailEntry::unavailable_names)
            .map(|(en, _)| en).collect();
        assert_eq!(gaps, [
            "Remote Play",
            #[cfg(not(target_os = "linux"))]
            "Compatibility",
            "Music", "Broadcast", "Voice",
        ]);
    }

    #[test]
    fn w11_compact_captured_group_spacing_and_scroll_do_not_create_focus_targets() {
        // Official o-76/o-78: first row begins at y=76, Display at y~427
        // after four 80px rows and a 31px gap. Row selection never targets a divider.
        let (slots, extent) = layout_rail_rows(rail_entries(), 80.0, 0.0, 30.4);
        assert_eq!((slots[0].top, slots[0].height), (0.0, 80.0));
        assert_eq!((slots[4].top, slots[4].height), (320.0, 30.4));
        assert!((76.0 + slots[5].top - 427.0).abs() < 1.0);
        assert_eq!(slots[3].entry.section(), Some(host::BLUETOOTH));
        assert_eq!(slots[4].entry.section(), None);
        assert_eq!(slots[4].entry.unavailable_names(), None);
        assert_eq!(slots[5].entry.section(), Some(host::DISPLAY));
        assert!((76.0 + slots[11].top - 907.0).abs() < 1.0);
        assert!(slots[13].entry == Divider && slots[14].entry == Live(host::GENERAL));
        let last = slots.last().unwrap();
        assert_eq!(extent, last.top + last.height);

        // Legacy entries do not carry gap slots; keep their exact pitch.
        let (legacy, extent) = layout_rail_rows([Live(0), Live(1), Live(2)], 64.0, 6.0, 0.0);
        assert_eq!(legacy.iter().map(|slot| slot.top).collect::<Vec<_>>(), [0.0, 70.0, 140.0]);
        assert_eq!(extent, 210.0);
    }

    #[test]
    fn readonly_family_and_cloud_are_unique_live_tail_entries_and_other_gaps_stay_passive() {
        let all: Vec<_> = rail_entries().collect();
        for id in [host::FRIENDS_CHAT, host::SETTINGS_HOME, host::INTERFACE, host::CLOUD_READOUT, host::FAMILY_READOUT] {
            assert_eq!(all.iter().filter(|entry| entry.section() == Some(id)).count(), 1);
        }
        let downloads = all.iter().position(|row| *row == Live(host::DOWNLOADS)).unwrap();
        assert_eq!(all[downloads + 1], Live(host::CLOUD_READOUT));
        assert_eq!(all[downloads + 2], Live(host::FAMILY_READOUT));
        assert!(host::is_new_local_steam_category(host::CLOUD_READOUT));
        assert!(host::is_new_local_steam_category(host::FAMILY_READOUT));
        for name in ["Remote Play", "Music", "Broadcast", "Voice"] {
            let row = all.iter().find(|row| row.unavailable_names().is_some_and(|(en, _)| en == name))
                .expect("explicit unsupported entry");
            assert_eq!(row.section(), None);
        }
        assert!(all.iter().all(|row| !row.unavailable_names()
            .is_some_and(|(name,_)| matches!(name, "Friends & Chat" | "Home" | "Interface" | "Cloud" | "Family"))));
    }

    #[test]
    fn only_theme_keys_move_and_empty_page_gets_no_fake_entry() {
        let rows = || {
            vec![
                button("unrelated-one"),
                button(DEFAULT_THEME),
                button(SKIN),
                button("theme-opt-local-choice"),
                button("theme-reload"),
                button("unrelated-two"),
            ]
        };
        assert_eq!(
            keys(&project(host::APPEARANCE, false, rows())),
            [SKIN, "unrelated-one", THEME_ENTRY, "unrelated-two"],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, true, rows())),
            [
                THEME_CRUMB,
                DEFAULT_THEME,
                "theme-opt-local-choice",
                "theme-reload"
            ],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, false, vec![button(SKIN)])),
            [SKIN]
        );
        // Even a same-named key on another category cannot enter this subpage.
        assert_eq!(
            keys(&project(host::STORAGE, true, vec![button(DEFAULT_THEME)])),
            [DEFAULT_THEME]
        );
    }
}
