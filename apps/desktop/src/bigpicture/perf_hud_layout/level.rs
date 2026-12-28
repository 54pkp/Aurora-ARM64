/// SteamOS 5-state performance overlay level (0 = Off .. 4 = FullVertical).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum PerfOverlayLevel {
    #[default]
    Off = 0,
    FpsOnly = 1,
    HorizontalBar = 2,
    DetailVertical = 3,
    FullVertical = 4,
}

impl PerfOverlayLevel {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 5] = [
        Self::Off,
        Self::FpsOnly,
        Self::HorizontalBar,
        Self::DetailVertical,
        Self::FullVertical,
    ];

    pub(crate) const fn is_visible(self) -> bool {
        !matches!(self, Self::Off)
    }
}
