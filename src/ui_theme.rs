//! Unified multi-theme palette registry shared by `prx init` and `prx chat`.
//!
//! Default theme is [`ThemeId::Jade`] (deep ink-emerald). Themes can be
//! switched live at runtime (`t` in `prx init --interactive`, `/theme <name>`
//! in `prx chat`), overridden via `PRX_THEME` / `PRX_CHAT_THEME`, and persisted
//! in `<state_dir>/state/theme`.

use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// RGB color triplet (feature-agnostic so both `crossterm` and `ratatui` use one source).
pub type Rgb = (u8, u8, u8);

/// Built-in terminal color themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ThemeId {
    /// Deep ink-emerald (default).
    Jade = 0,
    /// Quantum cyan-violet.
    Cyber = 1,
    /// Sovereign amber-gold.
    Amber = 2,
    /// Obsidian crimson.
    Crimson = 3,
    /// Monochrome obsidian.
    Mono = 4,
}

impl ThemeId {
    /// All built-in themes in cycle order.
    pub const ALL: [Self; 5] = [Self::Jade, Self::Cyber, Self::Amber, Self::Crimson, Self::Mono];

    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Jade => "jade",
            Self::Cyber => "cyber",
            Self::Amber => "amber",
            Self::Crimson => "crimson",
            Self::Mono => "mono",
        }
    }

    /// Short human description shown in `/theme` and autocomplete.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Jade => "Deep ink-emerald (default)",
            Self::Cyber => "Quantum cyan-violet",
            Self::Amber => "Sovereign amber-gold",
            Self::Crimson => "Obsidian crimson",
            Self::Mono => "Monochrome obsidian",
        }
    }

    /// Next theme in cycle order.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Jade => Self::Cyber,
            Self::Cyber => Self::Amber,
            Self::Amber => Self::Crimson,
            Self::Crimson => Self::Mono,
            Self::Mono => Self::Jade,
        }
    }

    /// Parse a theme name or friendly alias (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jade" | "ink" | "emerald" | "green" | "default" => Some(Self::Jade),
            "cyber" | "cyan" | "violet" | "dark" => Some(Self::Cyber),
            "amber" | "gold" | "orange" | "monokai" => Some(Self::Amber),
            "crimson" | "red" | "ruby" => Some(Self::Crimson),
            "mono" | "monochrome" | "gray" | "grey" | "light" => Some(Self::Mono),
            _ => None,
        }
    }

    #[must_use]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Cyber,
            2 => Self::Amber,
            3 => Self::Crimson,
            4 => Self::Mono,
            _ => Self::Jade,
        }
    }

    /// Full color palette for this theme.
    #[must_use]
    pub const fn palette(self) -> ThemePalette {
        match self {
            Self::Jade => ThemePalette {
                accent: (63, 209, 156),      // #3FD19C luminous jade
                accent_mid: (36, 168, 124),  // #24A87C emerald core
                accent_deep: (27, 138, 104), // #1B8A68 ink-green deep
                select_bg: (18, 73, 56),     // #124938 deep ink-green fill
                tint_bg: (20, 56, 45),       // #14382D subtle selection wash
                on_accent: (10, 28, 22),     // #0A1C16 dark ink text on bright accent
                rail: (74, 107, 96),         // #4A6B60 deep pine border/rail
                muted: (143, 174, 162),      // #8FAEA2 soft sage secondary text
                text: (234, 245, 240),       // #EAF5F0 cool jade-white
                success: (76, 224, 154),     // #4CE09A spring emerald
                attention: (240, 185, 91),   // #F0B95B warm amber
                failure: (239, 107, 115),    // #EF6B73 coral red
                ansi256_accent: 79,
                ansi256_mid: 36,
            },
            Self::Cyber => ThemePalette {
                accent: (76, 229, 255),       // #4CE5FF electric cyan
                accent_mid: (96, 168, 255),   // #60A8FF electric azure
                accent_deep: (158, 118, 255), // #9E76FF quantum violet
                select_bg: (21, 57, 89),      // #153959 deep cyber navy fill
                tint_bg: (22, 46, 70),        // #162E46 subtle navy wash
                on_accent: (10, 22, 34),      // #0A1622 dark navy on cyan
                rail: (82, 98, 120),          // #526278 cool slate rail
                muted: (146, 166, 192),       // #92A6C0 steel secondary
                text: (236, 245, 255),        // #ECF5FF ice white
                success: (78, 242, 178),      // #4EF2B2 mint green
                attention: (255, 198, 92),    // #FFC65C signal amber
                failure: (242, 108, 122),     // #F26C7A crimson alert
                ansi256_accent: 51,
                ansi256_mid: 39,
            },
            Self::Amber => ThemePalette {
                accent: (245, 185, 81),     // #F5B951 luminous amber
                accent_mid: (217, 140, 50), // #D98C32 warm bronze
                accent_deep: (158, 99, 32), // #9E6320 deep ochre
                select_bg: (74, 51, 20),    // #4A3314 deep amber fill
                tint_bg: (58, 41, 18),      // #3A2912 subtle ochre wash
                on_accent: (30, 20, 8),     // #1E1408 dark umber on amber
                rail: (120, 101, 82),       // #786552 warm umber rail
                muted: (191, 169, 146),     // #BFA992 soft sand secondary
                text: (250, 243, 232),      // #FAF3E8 warm ivory
                success: (116, 212, 144),   // #74D490 olive-mint ok
                attention: (255, 204, 102), // #FFCC66 bright gold
                failure: (239, 107, 107),   // #EF6B6B rust red
                ansi256_accent: 221,
                ansi256_mid: 172,
            },
            Self::Crimson => ThemePalette {
                accent: (242, 109, 125),    // #F26D7D luminous coral-crimson
                accent_mid: (201, 67, 88),  // #C94358 deep crimson
                accent_deep: (142, 41, 60), // #8E293C dark garnet
                select_bg: (74, 24, 36),    // #4A1824 deep garnet fill
                tint_bg: (56, 20, 30),      // #38141E subtle garnet wash
                on_accent: (28, 10, 14),    // #1C0A0E dark obsidian on coral
                rail: (120, 88, 98),        // #785862 ash-rose rail
                muted: (184, 156, 164),     // #B89CA4 muted rose-slate
                text: (250, 240, 242),      // #FAF0F2 pearl white
                success: (92, 214, 156),    // #5CD69C jade ok
                attention: (245, 190, 96),  // #F5BE60 amber notice
                failure: (255, 92, 112),    // #FF5C70 signal red
                ansi256_accent: 204,
                ansi256_mid: 161,
            },
            Self::Mono => ThemePalette {
                accent: (224, 230, 236),      // #E0E6EC crisp silver
                accent_mid: (168, 178, 188),  // #A8B2BC mid graphite
                accent_deep: (110, 120, 130), // #6E7882 deep pewter
                select_bg: (46, 52, 59),      // #2E343B obsidian charcoal fill
                tint_bg: (38, 43, 49),        // #262B31 subtle graphite wash
                on_accent: (16, 18, 22),      // #101216 obsidian on silver
                rail: (88, 96, 104),          // #586068 dim rail
                muted: (148, 157, 166),       // #949DA6 neutral gray
                text: (244, 247, 250),        // #F4F7FA pure white
                success: (126, 214, 164),     // #7ED6A4 restrained green
                attention: (236, 194, 108),   // #ECC26C muted amber
                failure: (232, 114, 118),     // #E87276 restrained red
                ansi256_accent: 253,
                ansi256_mid: 248,
            },
        }
    }
}

/// Semantic color tokens for one theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub accent: Rgb,
    pub accent_mid: Rgb,
    pub accent_deep: Rgb,
    pub select_bg: Rgb,
    pub tint_bg: Rgb,
    pub on_accent: Rgb,
    pub rail: Rgb,
    pub muted: Rgb,
    pub text: Rgb,
    pub success: Rgb,
    pub attention: Rgb,
    pub failure: Rgb,
    pub ansi256_accent: u8,
    pub ansi256_mid: u8,
}

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(ThemeId::Jade as u8);
static STATE_DIR: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

fn env_theme_override() -> Option<ThemeId> {
    if cfg!(test) {
        return None;
    }
    for var in ["PRX_THEME", "PRX_CHAT_THEME"] {
        if let Ok(raw) = std::env::var(var) {
            if let Some(theme) = ThemeId::parse(&raw) {
                return Some(theme);
            }
        }
    }
    None
}

fn theme_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("state").join("theme")
}

/// Initialize the active theme from environment override or `<state_dir>/state/theme`.
pub fn init_for_state_dir(state_dir: &Path) {
    *STATE_DIR.lock() = Some(state_dir.to_path_buf());
    if let Some(env_theme) = env_theme_override() {
        ACTIVE_THEME.store(env_theme as u8, Ordering::Relaxed);
        return;
    }
    let path = theme_file_path(state_dir);
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Some(theme) = ThemeId::parse(&raw) {
            ACTIVE_THEME.store(theme as u8, Ordering::Relaxed);
            return;
        }
    }
    ACTIVE_THEME.store(ThemeId::Jade as u8, Ordering::Relaxed);
}

/// Return the currently active theme identifier.
#[must_use]
pub fn active_theme() -> ThemeId {
    ThemeId::from_u8(ACTIVE_THEME.load(Ordering::Relaxed))
}

/// Return the currently active color palette.
#[must_use]
pub fn active_palette() -> ThemePalette {
    active_theme().palette()
}

/// Set the active theme in memory.
pub fn set_active_theme(theme: ThemeId) {
    ACTIVE_THEME.store(theme as u8, Ordering::Relaxed);
}

/// Cycle to the next theme in memory and return it.
pub fn cycle_active_theme() -> ThemeId {
    let next = active_theme().next();
    set_active_theme(next);
    next
}

/// Persist a theme selection under `<state_dir>/state/theme`.
pub fn save_to_state_dir(state_dir: &Path, theme: ThemeId) -> std::io::Result<()> {
    let path = theme_file_path(state_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{}\n", theme.name()))
}

/// Set the active theme and persist it if a state directory was registered.
pub fn set_and_persist_theme(theme: ThemeId) -> bool {
    set_active_theme(theme);
    let maybe_dir = STATE_DIR.lock().clone();
    maybe_dir.is_some_and(|dir| save_to_state_dir(&dir, theme).is_ok())
}

/// Format the user-facing `/theme` summary text.
#[must_use]
pub fn format_theme_list() -> String {
    let current = active_theme();
    let mut out = format!("Current theme: {}\nAvailable themes:\n", current.name());
    for theme in ThemeId::ALL {
        let marker = if theme == current { "*" } else { " " };
        out.push_str(&format!("  {marker} {:<8} {}\n", theme.name(), theme.description()));
    }
    out.push_str("Switch live: /theme <name>  (or PRX_THEME=<name> prx chat)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_is_jade_and_all_names_roundtrip() {
        assert_eq!(ThemeId::parse("jade"), Some(ThemeId::Jade));
        assert_eq!(ThemeId::parse("ink"), Some(ThemeId::Jade));
        assert_eq!(ThemeId::parse("cyber"), Some(ThemeId::Cyber));
        assert_eq!(ThemeId::parse("amber"), Some(ThemeId::Amber));
        assert_eq!(ThemeId::parse("crimson"), Some(ThemeId::Crimson));
        assert_eq!(ThemeId::parse("mono"), Some(ThemeId::Mono));
        assert_eq!(ThemeId::parse("unknown-theme"), None);
        for theme in ThemeId::ALL {
            assert_eq!(ThemeId::parse(theme.name()), Some(theme));
        }
    }

    #[test]
    fn cycle_visits_all_themes_and_wraps() {
        let mut cur = ThemeId::Jade;
        for _ in 0..ThemeId::ALL.len() {
            cur = cur.next();
        }
        assert_eq!(cur, ThemeId::Jade);
    }

    #[test]
    fn persist_and_reload_theme_from_state_dir() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        save_to_state_dir(tmp.path(), ThemeId::Amber).expect("save theme");
        let loaded = std::fs::read_to_string(theme_file_path(tmp.path())).expect("read theme");
        assert_eq!(ThemeId::parse(&loaded), Some(ThemeId::Amber));
    }
}
