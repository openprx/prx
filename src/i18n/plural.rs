//! CLDR integer plural category selection for all 15 shipped locales.

use super::locale::LocaleId;

/// CLDR plural categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    #[must_use]
    pub const fn as_suffix(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// All CLDR plural categories required for a locale to serve a plural message.
#[must_use]
pub const fn required_categories(locale: LocaleId) -> &'static [PluralCategory] {
    match locale {
        LocaleId::ZhCn | LocaleId::ZhTw | LocaleId::Ja | LocaleId::Ko | LocaleId::Id => &[PluralCategory::Other],
        LocaleId::En | LocaleId::De | LocaleId::Hi | LocaleId::Tr => &[PluralCategory::One, PluralCategory::Other],
        LocaleId::Es | LocaleId::Fr | LocaleId::It | LocaleId::PtBr => {
            &[PluralCategory::One, PluralCategory::Many, PluralCategory::Other]
        }
        LocaleId::Ru => &[
            PluralCategory::One,
            PluralCategory::Few,
            PluralCategory::Many,
            PluralCategory::Other,
        ],
        LocaleId::Ar => &[
            PluralCategory::Zero,
            PluralCategory::One,
            PluralCategory::Two,
            PluralCategory::Few,
            PluralCategory::Many,
            PluralCategory::Other,
        ],
        #[cfg(debug_assertions)]
        LocaleId::EnXa | LocaleId::ArXb => &[PluralCategory::One, PluralCategory::Other],
    }
}

/// Select the CLDR plural category for a non-negative integer count.
#[must_use]
pub const fn select_category(locale: LocaleId, count: u64) -> PluralCategory {
    match locale {
        LocaleId::ZhCn | LocaleId::ZhTw | LocaleId::Ja | LocaleId::Ko | LocaleId::Id => PluralCategory::Other,
        LocaleId::En | LocaleId::De | LocaleId::Tr => {
            if count == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        #[cfg(debug_assertions)]
        LocaleId::EnXa | LocaleId::ArXb => {
            if count == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        LocaleId::Hi => {
            if count <= 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        LocaleId::Fr | LocaleId::PtBr => {
            if count <= 1 {
                PluralCategory::One
            } else if count >= 1_000_000 && count % 1_000_000 == 0 {
                PluralCategory::Many
            } else {
                PluralCategory::Other
            }
        }
        LocaleId::Es | LocaleId::It => {
            if count == 1 {
                PluralCategory::One
            } else if count >= 1_000_000 && count % 1_000_000 == 0 {
                PluralCategory::Many
            } else {
                PluralCategory::Other
            }
        }
        LocaleId::Ru => {
            let mod10 = count % 10;
            let mod100 = count % 100;
            if mod10 == 1 && mod100 != 11 {
                PluralCategory::One
            } else if matches!(mod10, 2..=4) && !matches!(mod100, 12..=14) {
                PluralCategory::Few
            } else if mod10 == 0 || matches!(mod10, 5..=9) || matches!(mod100, 11..=14) {
                PluralCategory::Many
            } else {
                PluralCategory::Other
            }
        }
        LocaleId::Ar => {
            let mod100 = count % 100;
            if count == 0 {
                PluralCategory::Zero
            } else if count == 1 {
                PluralCategory::One
            } else if count == 2 {
                PluralCategory::Two
            } else if matches!(mod100, 3..=10) {
                PluralCategory::Few
            } else if matches!(mod100, 11..=99) {
                PluralCategory::Many
            } else {
                PluralCategory::Other
            }
        }
    }
}
