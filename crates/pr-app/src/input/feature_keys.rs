//! Rust-only, no C# counterpart: the keys that work only while a feature takes them
//! (`shortcut_router::RouteState::features`).

/// A key of a feature. The code is the `action_index` of a `ReviewCommandType::Feature` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FeatureKey {
    SecondToggle = 0,
    SecondMode = 1,
    SecondLock = 2,
    StackGroup = 3,
    StackUngroup = 4,
    StackToggle = 5,
    StackTop = 6,
    SlidePause = 7,
    SlideStop = 8,
    VideoPlay = 9,
    VideoBack = 10,
    VideoForward = 11,
    VideoMute = 12,
    /// Only the picks, or every flag again (Classic).
    PickFilter = 13,
}

impl FeatureKey {
    /// In the order of [`code`](Self::code).
    pub const ALL: [Self; 14] = [
        Self::SecondToggle,
        Self::SecondMode,
        Self::SecondLock,
        Self::StackGroup,
        Self::StackUngroup,
        Self::StackToggle,
        Self::StackTop,
        Self::SlidePause,
        Self::SlideStop,
        Self::VideoPlay,
        Self::VideoBack,
        Self::VideoForward,
        Self::VideoMute,
        Self::PickFilter,
    ];

    pub const fn code(self) -> i32 {
        self as i32
    }

    /// The key behind a code; `None` out of range.
    pub fn from_code(code: i32) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.code() == code)
    }

    /// Holding the key down runs it again and again.
    pub const fn repeats(self) -> bool {
        matches!(self, Self::VideoBack | Self::VideoForward)
    }
}

/// The feature keys that are on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FeatureKeySet(u16);

impl FeatureKeySet {
    pub fn insert(&mut self, key: FeatureKey) {
        self.0 |= 1 << key as u8;
    }

    pub fn contains(self, key: FeatureKey) -> bool {
        self.0 & (1 << key as u8) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl FromIterator<FeatureKey> for FeatureKeySet {
    fn from_iter<I: IntoIterator<Item = FeatureKey>>(keys: I) -> Self {
        let mut set = Self::default();
        for key in keys {
            set.insert(key);
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::key_id::KeyId;
    use crate::input::key_mapping::from_virtual_key;

    #[test]
    fn codes_follow_the_order_of_the_list_and_round_trip() {
        for (code, key) in (0..).zip(FeatureKey::ALL) {
            assert_eq!(key.code(), code, "{key:?}");
            assert_eq!(FeatureKey::from_code(code), Some(key));
        }
        assert_eq!(FeatureKey::from_code(-1), None);
        assert_eq!(FeatureKey::from_code(13), None);
    }

    #[test]
    fn a_set_holds_exactly_the_inserted_keys() {
        assert!(FeatureKeySet::default().is_empty());
        for inserted in FeatureKey::ALL {
            let set: FeatureKeySet = [inserted].into_iter().collect();
            assert!(!set.is_empty());
            for key in FeatureKey::ALL {
                assert_eq!(set.contains(key), key == inserted, "{inserted:?} {key:?}");
            }
        }
    }

    #[test]
    fn the_window_reports_every_physical_key_of_a_feature() {
        for (virtual_key, key) in [
            (0x1B, KeyId::ESCAPE),
            (0x20, KeyId::SPACE),
            (0x47, KeyId::G),
            (0x53, KeyId::S),
            (0x7B, KeyId::F12),
            (0xBC, KeyId::OEM_COMMA),
            (0xBE, KeyId::OEM_PERIOD),
            (0xBF, KeyId::OEM2),
        ] {
            assert_eq!(from_virtual_key(virtual_key, false), key, "{virtual_key:#x}");
        }
    }
}
