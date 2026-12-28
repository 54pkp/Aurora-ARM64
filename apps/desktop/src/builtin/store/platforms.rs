//! Local Store OS preferences and conservative projection of existing catalog data.

pub(super) const LABELS: [&str; 3] = ["Windows", "macOS", "Linux"];
const ALL: u8 = 0b111;
const WIN: u8 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PlatformSelection(u8);

impl PlatformSelection {
    pub(super) fn from_mask(mask: u8) -> Self {
        Self(mask & ALL)
    }

    pub(super) fn mask(self) -> u8 {
        self.0
    }

    pub(super) fn active(self) -> bool {
        self.0 != 0
    }

    pub(super) fn selected(self, id: u8) -> bool {
        id < LABELS.len() as u8 && self.0 & (1u8 << id) != 0
    }

    pub(super) fn toggle(self, id: u8) -> Self {
        if id < LABELS.len() as u8 { Self(self.0 ^ (1u8 << id)) } else { self }
    }

    pub(super) fn accepts(self, confirmed: u8) -> bool {
        !self.active() || self.0 & confirmed != 0
    }
}

/// QueryItem and Details map *missing* platform data to (true, false, false).
/// Only a tuple distinct from that sentinel can provide positive evidence here;
/// an explicit Windows-only release cannot be distinguished at this boundary.
pub(super) fn query_witness((win, mac, linux): (bool, bool, bool)) -> u8 {
    if (win, mac, linux) == (true, false, false) {
        return 0;
    }
    u8::from(win) | (u8::from(mac) << 1) | (u8::from(linux) << 2)
}

/// Only the legacy StoreFront parser's explicit windows_available flag is a
/// witness. Do not use search Items, which can inherit the decoded sentinel.
pub(super) fn front_witness(windows_available: bool) -> u8 {
    if windows_available { WIN } else { 0 }
}

pub(super) fn windows_confirmed(witness: u8) -> bool {
    witness & WIN != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_is_explicit_ordered_union_and_last_deselect_restores_all() {
        let empty = PlatformSelection::default();
        assert!(empty.accepts(0));
        let two = empty.toggle(0).toggle(2);
        assert!(two.selected(0) && two.selected(2) && !two.selected(1));
        assert!(two.accepts(0b001) && two.accepts(0b100));
        assert!(!two.accepts(0b010) && !two.accepts(0));
        assert_eq!(two.toggle(255), two);
        assert_eq!(two.toggle(0).toggle(2), empty);
        assert_eq!(PlatformSelection::from_mask(0x81), empty.toggle(0));
    }

    #[test]
    fn weak_or_missing_platform_data_never_synthesizes_support() {
        assert_eq!(query_witness((true, false, false)), 0);
        assert_eq!(query_witness((false, false, false)), 0);
        assert_eq!(query_witness((false, true, false)), 0b010);
        assert_eq!(query_witness((true, false, true)), 0b101);
        assert_eq!(front_witness(false), 0);
        assert!(windows_confirmed(front_witness(true)));
    }
}
