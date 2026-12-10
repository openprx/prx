//! BCP 47 locale definitions and resolution aligned with Ramflux's 15 shipped locales.

/// Text and layout direction of a locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Ltr,
    Rtl,
}

/// Shipped BCP 47 locale tags (plus debug-only pseudo-locales).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LocaleId {
    En = 0,
    ZhCn = 1,
    ZhTw = 2,
    Ja = 3,
    Ko = 4,
    Es = 5,
    Fr = 6,
    De = 7,
    PtBr = 8,
    Ru = 9,
    Ar = 10,
    Hi = 11,
    Id = 12,
    Tr = 13,
    It = 14,
    #[cfg(debug_assertions)]
    EnXa = 15,
    #[cfg(debug_assertions)]
    ArXb = 16,
}

/// Metadata for one shipped locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocaleMeta {
    pub id: LocaleId,
    pub tag: &'static str,
    pub name_key: &'static str,
    pub direction: Direction,
}

/// Fifteen launch languages in exact Ramflux picker order.
pub const SHIPPED: [LocaleMeta; 15] = [
    LocaleMeta {
        id: LocaleId::En,
        tag: "en",
        name_key: "locale.name.en",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::ZhCn,
        tag: "zh-CN",
        name_key: "locale.name.zh-CN",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::ZhTw,
        tag: "zh-TW",
        name_key: "locale.name.zh-TW",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Ja,
        tag: "ja",
        name_key: "locale.name.ja",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Ko,
        tag: "ko",
        name_key: "locale.name.ko",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Es,
        tag: "es",
        name_key: "locale.name.es",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Fr,
        tag: "fr",
        name_key: "locale.name.fr",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::De,
        tag: "de",
        name_key: "locale.name.de",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::PtBr,
        tag: "pt-BR",
        name_key: "locale.name.pt-BR",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Ru,
        tag: "ru",
        name_key: "locale.name.ru",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Ar,
        tag: "ar",
        name_key: "locale.name.ar",
        direction: Direction::Rtl,
    },
    LocaleMeta {
        id: LocaleId::Hi,
        tag: "hi",
        name_key: "locale.name.hi",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Id,
        tag: "id",
        name_key: "locale.name.id",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::Tr,
        tag: "tr",
        name_key: "locale.name.tr",
        direction: Direction::Ltr,
    },
    LocaleMeta {
        id: LocaleId::It,
        tag: "it",
        name_key: "locale.name.it",
        direction: Direction::Ltr,
    },
];

/// Operator selection: follow system locale or pin a specific locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocaleSelection {
    FollowSystem,
    Explicit(LocaleId),
}

impl LocaleId {
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::Es => "es",
            Self::Fr => "fr",
            Self::De => "de",
            Self::PtBr => "pt-BR",
            Self::Ru => "ru",
            Self::Ar => "ar",
            Self::Hi => "hi",
            Self::Id => "id",
            Self::Tr => "tr",
            Self::It => "it",
            #[cfg(debug_assertions)]
            Self::EnXa => "en-XA",
            #[cfg(debug_assertions)]
            Self::ArXb => "ar-XB",
        }
    }

    #[must_use]
    pub const fn name_key(self) -> &'static str {
        match self {
            Self::En => "locale.name.en",
            Self::ZhCn => "locale.name.zh-CN",
            Self::ZhTw => "locale.name.zh-TW",
            Self::Ja => "locale.name.ja",
            Self::Ko => "locale.name.ko",
            Self::Es => "locale.name.es",
            Self::Fr => "locale.name.fr",
            Self::De => "locale.name.de",
            Self::PtBr => "locale.name.pt-BR",
            Self::Ru => "locale.name.ru",
            Self::Ar => "locale.name.ar",
            Self::Hi => "locale.name.hi",
            Self::Id => "locale.name.id",
            Self::Tr => "locale.name.tr",
            Self::It => "locale.name.it",
            #[cfg(debug_assertions)]
            Self::EnXa => "locale.name.en-XA",
            #[cfg(debug_assertions)]
            Self::ArXb => "locale.name.ar-XB",
        }
    }

    #[must_use]
    pub const fn direction(self) -> Direction {
        match self {
            Self::Ar => Direction::Rtl,
            #[cfg(debug_assertions)]
            Self::ArXb => Direction::Rtl,
            _ => Direction::Ltr,
        }
    }

    #[must_use]
    pub const fn is_pseudo(self) -> bool {
        match self {
            #[cfg(debug_assertions)]
            Self::EnXa | Self::ArXb => true,
            _ => false,
        }
    }

    #[must_use]
    pub(crate) const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::ZhCn,
            2 => Self::ZhTw,
            3 => Self::Ja,
            4 => Self::Ko,
            5 => Self::Es,
            6 => Self::Fr,
            7 => Self::De,
            8 => Self::PtBr,
            9 => Self::Ru,
            10 => Self::Ar,
            11 => Self::Hi,
            12 => Self::Id,
            13 => Self::Tr,
            14 => Self::It,
            #[cfg(debug_assertions)]
            15 => Self::EnXa,
            #[cfg(debug_assertions)]
            16 => Self::ArXb,
            _ => Self::En,
        }
    }

    /// Parse an exact shipped tag (or debug pseudo-locale in debug builds).
    #[must_use]
    pub fn parse_exact(raw: &str) -> Option<Self> {
        let normalized = normalize_bcp47_tag(raw);
        match normalized.as_str() {
            "en" => Some(Self::En),
            "zh-cn" => Some(Self::ZhCn),
            "zh-tw" => Some(Self::ZhTw),
            "ja" => Some(Self::Ja),
            "ko" => Some(Self::Ko),
            "es" => Some(Self::Es),
            "fr" => Some(Self::Fr),
            "de" => Some(Self::De),
            "pt-br" => Some(Self::PtBr),
            "ru" => Some(Self::Ru),
            "ar" => Some(Self::Ar),
            "hi" => Some(Self::Hi),
            "id" => Some(Self::Id),
            "tr" => Some(Self::Tr),
            "it" => Some(Self::It),
            #[cfg(debug_assertions)]
            "en-xa" => Some(Self::EnXa),
            #[cfg(debug_assertions)]
            "ar-xb" => Some(Self::ArXb),
            _ => None,
        }
    }

    /// Next locale in quick interactive cycle (`en <-> zh-CN` or full shipped list).
    #[must_use]
    pub const fn next_shipped(self) -> Self {
        match self {
            Self::En => Self::ZhCn,
            Self::ZhCn => Self::ZhTw,
            Self::ZhTw => Self::Ja,
            Self::Ja => Self::Ko,
            Self::Ko => Self::Es,
            Self::Es => Self::Fr,
            Self::Fr => Self::De,
            Self::De => Self::PtBr,
            Self::PtBr => Self::Ru,
            Self::Ru => Self::Ar,
            Self::Ar => Self::Hi,
            Self::Hi => Self::Id,
            Self::Id => Self::Tr,
            Self::Tr => Self::It,
            Self::It => Self::En,
            #[cfg(debug_assertions)]
            Self::EnXa | Self::ArXb => Self::En,
        }
    }
}

/// Normalize POSIX/BCP-47 inputs such as `zh_CN.UTF-8`, `en_US@euro`, `zh-Hant-HK`.
fn normalize_bcp47_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed.split(['.', '@']).next().unwrap_or("");
    base.replace('_', "-").to_ascii_lowercase()
}

/// Resolve any POSIX or BCP 47 tag to a shipped locale using Ramflux's exact rule:
/// 1. Exact tag match (including debug pseudo-locales in debug builds).
/// 2. Chinese script/region matching (`zh-Hant`, `zh-TW`, `zh-HK`, `zh-MO` -> `zh-TW`; other `zh*` -> `zh-CN`).
/// 3. Language-only fallback (`pt-PT` -> `pt-BR`, `ar-EG` -> `ar`, etc.).
/// 4. English (`en`).
#[must_use]
pub fn resolve(raw: &str) -> LocaleId {
    if let Some(exact) = LocaleId::parse_exact(raw) {
        return exact;
    }
    let normalized = normalize_bcp47_tag(raw);
    if normalized.is_empty() || matches!(normalized.as_str(), "c" | "posix") {
        return LocaleId::En;
    }
    let parts: Vec<&str> = normalized.split('-').collect();
    let Some(lang) = parts.first().copied() else {
        return LocaleId::En;
    };
    if lang == "zh" {
        let traditional = parts
            .iter()
            .skip(1)
            .any(|seg| matches!(*seg, "hant" | "tw" | "hk" | "mo"));
        return if traditional { LocaleId::ZhTw } else { LocaleId::ZhCn };
    }
    match lang {
        "en" => LocaleId::En,
        "ja" => LocaleId::Ja,
        "ko" => LocaleId::Ko,
        "es" => LocaleId::Es,
        "fr" => LocaleId::Fr,
        "de" => LocaleId::De,
        "pt" => LocaleId::PtBr,
        "ru" => LocaleId::Ru,
        "ar" => LocaleId::Ar,
        "hi" => LocaleId::Hi,
        "id" | "in" => LocaleId::Id,
        "tr" => LocaleId::Tr,
        "it" => LocaleId::It,
        _ => LocaleId::En,
    }
}

/// Parse an explicit operator selection (`auto`/`system` or any valid BCP 47 tag).
#[must_use]
pub fn parse_selection(raw: &str) -> Option<LocaleSelection> {
    let normalized = normalize_bcp47_tag(raw);
    if matches!(normalized.as_str(), "auto" | "system" | "follow-system" | "follow") {
        return Some(LocaleSelection::FollowSystem);
    }
    if let Some(exact) = LocaleId::parse_exact(&normalized) {
        return Some(LocaleSelection::Explicit(exact));
    }
    // Accept friendly shorthand tags like `zh`, `pt`, `zh-hk`, `en-us`, `es-mx`
    let first = normalized.split('-').next().unwrap_or("");
    if matches!(
        first,
        "en" | "zh" | "ja" | "ko" | "es" | "fr" | "de" | "pt" | "ru" | "ar" | "hi" | "id" | "in" | "tr" | "it"
    ) {
        return Some(LocaleSelection::Explicit(resolve(&normalized)));
    }
    None
}

/// Detect the operating system's preferred locale from POSIX env vars.
#[must_use]
pub fn detect_system_locale() -> LocaleId {
    if cfg!(test) {
        return LocaleId::En;
    }
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return resolve(trimmed);
            }
        }
    }
    LocaleId::En
}
