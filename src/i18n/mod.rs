//! Unified CLI and TUI internationalization aligned with Ramflux's 15 shipped locales.
//!
//! Priority chain (highest to lowest):
//! 1. `--lang <tag>` CLI flag
//! 2. `PRX_LANG` environment variable
//! 3. `<state_dir>/state/locale` persisted preference
//! 4. System locale (`LC_ALL`, `LC_MESSAGES`, `LANG`) via BCP 47 matching
//! 5. English (`en`)

pub mod bidi;
pub mod catalog;
pub mod cli_help;
pub mod locale;
pub mod plural;

pub use cli_help::localize_clap_command;
pub use locale::{
    Direction, LocaleId, LocaleMeta, LocaleSelection, SHIPPED, detect_system_locale, parse_selection, resolve,
};

use parking_lot::Mutex;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(LocaleId::En as u8);
static FOLLOW_SYSTEM: AtomicBool = AtomicBool::new(true);
static CLI_LOCKED: AtomicBool = AtomicBool::new(false);
static STATE_DIR: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

fn locale_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("state").join("locale")
}

fn env_locale_override() -> Option<LocaleSelection> {
    if cfg!(test) {
        return None;
    }
    let raw = std::env::var("PRX_LANG").ok()?;
    parse_selection(&raw)
}

fn apply_selection(selection: LocaleSelection) {
    match selection {
        LocaleSelection::FollowSystem => {
            FOLLOW_SYSTEM.store(true, Ordering::Relaxed);
            ACTIVE_LOCALE.store(detect_system_locale() as u8, Ordering::Relaxed);
        }
        LocaleSelection::Explicit(id) => {
            FOLLOW_SYSTEM.store(false, Ordering::Relaxed);
            ACTIVE_LOCALE.store(id as u8, Ordering::Relaxed);
        }
    }
}

/// Pre-scan process argv for `--lang` / `--config-dir` before `clap` renders `--help`.
pub fn init_from_cli_args<I>(args: I)
where
    I: IntoIterator<Item = OsString>,
{
    let mut cli_lang: Option<String> = None;
    let mut cli_config_dir: Option<PathBuf> = None;
    let mut iter = args.into_iter().skip(1);

    while let Some(arg) = iter.next() {
        let Some(text) = arg.to_str() else {
            continue;
        };
        if text == "--lang" {
            if let Some(val) = iter.next().and_then(|v| v.into_string().ok()) {
                cli_lang = Some(val);
            }
        } else if let Some(val) = text.strip_prefix("--lang=") {
            cli_lang = Some(val.to_string());
        } else if text == "--config-dir" {
            if let Some(val) = iter.next() {
                cli_config_dir = Some(PathBuf::from(val));
            }
        } else if let Some(val) = text.strip_prefix("--config-dir=") {
            cli_config_dir = Some(PathBuf::from(val));
        }
    }

    if let Some(ref raw) = cli_lang {
        if let Some(selection) = parse_selection(raw) {
            CLI_LOCKED.store(true, Ordering::Relaxed);
            apply_selection(selection);
            if let Some(dir) = cli_config_dir {
                *STATE_DIR.lock() = Some(dir);
            }
            return;
        }
    }

    let state_dir = cli_config_dir
        .or_else(|| std::env::var_os("OPENPRX_CONFIG_DIR").map(PathBuf::from))
        .or_else(|| crate::config::user_home_dir().map(|h| h.join(".openprx")));
    if let Some(dir) = state_dir {
        init_for_state_dir(&dir);
    } else if let Some(selection) = env_locale_override() {
        apply_selection(selection);
    } else {
        apply_selection(LocaleSelection::FollowSystem);
    }
}

/// Initialize locale for a known PRX state directory unless locked by `--lang`.
pub fn init_for_state_dir(state_dir: &Path) {
    *STATE_DIR.lock() = Some(state_dir.to_path_buf());
    if CLI_LOCKED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(selection) = env_locale_override() {
        apply_selection(selection);
        return;
    }
    let path = locale_file_path(state_dir);
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Some(selection) = parse_selection(&raw) {
            apply_selection(selection);
            return;
        }
    }
    apply_selection(LocaleSelection::FollowSystem);
}

/// Return the currently resolved active locale.
#[must_use]
pub fn active_locale() -> LocaleId {
    LocaleId::from_u8(ACTIVE_LOCALE.load(Ordering::Relaxed))
}

/// Return whether the active selection is `Follow system`.
#[must_use]
pub fn is_follow_system() -> bool {
    FOLLOW_SYSTEM.load(Ordering::Relaxed)
}

/// Set the active locale in memory.
pub fn set_locale(selection: LocaleSelection) {
    apply_selection(selection);
}

/// Cycle quickly between shipped locales in memory and return the new locale.
pub fn cycle_active_locale() -> LocaleId {
    let next = match active_locale() {
        LocaleId::En => LocaleId::ZhCn,
        LocaleId::ZhCn => LocaleId::En,
        other => other.next_shipped(),
    };
    apply_selection(LocaleSelection::Explicit(next));
    next
}

/// Persist locale selection (`auto` or BCP 47 tag) to `<state_dir>/state/locale`.
pub fn save_to_state_dir(state_dir: &Path, selection: LocaleSelection) -> std::io::Result<()> {
    let path = locale_file_path(state_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = match selection {
        LocaleSelection::FollowSystem => "auto",
        LocaleSelection::Explicit(id) => id.tag(),
    };
    std::fs::write(path, format!("{text}\n"))
}

/// Persist the current active selection into `state_dir`.
pub fn save_current_to_state_dir(state_dir: &Path) -> std::io::Result<()> {
    let selection = if is_follow_system() {
        LocaleSelection::FollowSystem
    } else {
        LocaleSelection::Explicit(active_locale())
    };
    save_to_state_dir(state_dir, selection)
}

/// Set active locale and persist it when a state directory is registered.
pub fn set_and_persist_locale(selection: LocaleSelection) -> bool {
    apply_selection(selection);
    let maybe_dir = STATE_DIR.lock().clone();
    maybe_dir.is_some_and(|dir| save_to_state_dir(&dir, selection).is_ok())
}

/// Native endonym of `locale` (e.g. `English`, `zh-CN` native name).
#[must_use]
pub fn locale_endonym(locale: LocaleId) -> String {
    catalog::lookup(LocaleId::En, locale.name_key())
}

/// Translate a flat dot-key in the currently active locale.
#[must_use]
pub fn tr(key: &str) -> String {
    catalog::lookup(active_locale(), key)
}

/// Translate a key with `%{name}` arguments in the currently active locale.
#[must_use]
pub fn tr_args(key: &str, args: &[(&str, &str)]) -> String {
    catalog::lookup_args(active_locale(), key, args)
}

/// Translate a CLDR plural message in the currently active locale.
#[must_use]
pub fn tr_count(base_key: &str, count: u64, extra_args: &[(&str, &str)]) -> String {
    catalog::lookup_count(active_locale(), base_key, count, extra_args)
}

/// Format the user-facing `/lang` overview text in the active locale.
#[must_use]
pub fn format_locale_list() -> String {
    let current = active_locale();
    let follow_tag = if is_follow_system() {
        format!("{} ({})", current.tag(), tr("chat.lang.follow_system"))
    } else {
        current.tag().to_string()
    };
    let mut out = tr_args("chat.lang.current", &[("locale", &follow_tag)]);
    out.push('\n');
    out.push_str(&tr("chat.lang.available"));
    out.push('\n');
    let auto_mark = if is_follow_system() { "*" } else { " " };
    out.push_str(&format!(
        "  {auto_mark} {:<8} {}\n",
        "auto",
        tr("chat.lang.follow_system")
    ));
    for meta in SHIPPED {
        let mark = if !is_follow_system() && meta.id == current {
            "*"
        } else {
            " "
        };
        let endonym = locale_endonym(meta.id);
        out.push_str(&format!("  {mark} {:<8} {endonym}\n", meta.tag));
    }
    out.push_str(&tr("chat.lang.usage"));
    out
}

#[cfg(test)]
mod tests;
