//! Embedded flat-JSON locale catalogue loader, fallback lookup, and pseudo-locales.

use super::bidi;
use super::locale::{LocaleId, SHIPPED};
use super::plural::{PluralCategory, required_categories, select_category};
use rust_embed::RustEmbed;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(RustEmbed)]
#[folder = "locales/cli"]
pub(crate) struct CliLocaleAssets;

pub(crate) type CatalogMap = HashMap<String, Option<String>>;

struct LoadedCatalogs {
    by_tag: HashMap<&'static str, CatalogMap>,
}

static CATALOGS: OnceLock<LoadedCatalogs> = OnceLock::new();

fn loaded() -> &'static LoadedCatalogs {
    CATALOGS.get_or_init(|| {
        let mut by_tag = HashMap::new();
        for meta in SHIPPED {
            let filename = format!("{}.json", meta.tag);
            let parsed = CliLocaleAssets::get(&filename)
                .and_then(|file| serde_json::from_slice::<CatalogMap>(file.data.as_ref()).ok())
                .unwrap_or_default();
            by_tag.insert(meta.tag, parsed);
        }
        LoadedCatalogs { by_tag }
    })
}

fn lookup_exact(tag: &'static str, key: &str) -> Option<&'static str> {
    loaded()
        .by_tag
        .get(tag)
        .and_then(|map| map.get(key))
        .and_then(Option::as_deref)
        .filter(|val| !val.is_empty())
}

fn lookup_with_fallback(locale: LocaleId, key: &str) -> Option<&'static str> {
    if !locale.is_pseudo() {
        if let Some(found) = lookup_exact(locale.tag(), key) {
            return Some(found);
        }
    }
    lookup_exact("en", key)
}

#[cfg(debug_assertions)]
fn pseudo_transform(locale: LocaleId, text: &str) -> String {
    match locale {
        LocaleId::EnXa => {
            let mut out = String::from("[");
            let mut in_placeholder = false;
            let chars: Vec<char> = text.chars().collect();
            let mut idx = 0usize;
            while idx < chars.len() {
                let ch = chars.get(idx).copied().unwrap_or(' ');
                if ch == '%' && chars.get(idx + 1) == Some(&'{') {
                    in_placeholder = true;
                }
                if in_placeholder {
                    out.push(ch);
                    if ch == '}' {
                        in_placeholder = false;
                    }
                } else {
                    match ch {
                        'a' => out.push_str("\u{00E5}a"),
                        'e' => out.push_str("\u{00EB}e"),
                        'i' => out.push('\u{00EF}'),
                        'o' => out.push_str("\u{00F6}o"),
                        'u' => out.push('\u{00FC}'),
                        'A' => out.push('\u{00C5}'),
                        'E' => out.push('\u{00CB}'),
                        'O' => out.push('\u{00D6}'),
                        other => out.push(other),
                    }
                }
                idx = idx.saturating_add(1);
            }
            out.push(']');
            out
        }
        LocaleId::ArXb => {
            let mut out = String::from("\u{2067}");
            out.push_str(text);
            out.push('\u{2069}');
            out
        }
        _ => text.to_string(),
    }
}

/// Translate a key without arguments in `locale`, falling back to English and finally the key itself.
#[must_use]
pub fn lookup(locale: LocaleId, key: &str) -> String {
    let raw = lookup_with_fallback(locale, key).unwrap_or(key);
    #[cfg(debug_assertions)]
    if locale.is_pseudo() && !key.starts_with("locale.name.") && !key.starts_with("format.") {
        return pseudo_transform(locale, raw);
    }
    raw.to_string()
}

/// Substitute `%{name}` placeholders with bidi-isolated arguments.
#[must_use]
pub fn format_template(locale: LocaleId, template: &str, args: &[(&str, &str)]) -> String {
    let mut rendered = template.to_string();
    for (name, value) in args {
        let needle = format!("%{{{name}}}");
        let isolated = bidi::argument(value, locale);
        rendered = rendered.replace(&needle, &isolated);
    }
    rendered
}

/// Translate a key with `%{name}` placeholder arguments.
#[must_use]
pub fn lookup_args(locale: LocaleId, key: &str, args: &[(&str, &str)]) -> String {
    let template = lookup(locale, key);
    format_template(locale, &template, args)
}

fn locale_has_complete_plural(tag: &'static str, locale: LocaleId, base_key: &str) -> bool {
    required_categories(locale).iter().all(|cat| {
        let full = format!("{base_key}.{}", cat.as_suffix());
        lookup_exact(tag, &full).is_some()
    })
}

/// Translate a CLDR plural message atomically (if a locale lacks any required
/// plural category for `base_key`, the entire message falls back to English
/// using English's plural rule).
#[must_use]
pub fn lookup_count(locale: LocaleId, base_key: &str, count: u64, extra_args: &[(&str, &str)]) -> String {
    let (resolved_locale, resolved_tag) =
        if !locale.is_pseudo() && locale_has_complete_plural(locale.tag(), locale, base_key) {
            (locale, locale.tag())
        } else {
            (LocaleId::En, "en")
        };
    let category = select_category(resolved_locale, count);
    let key = format!("{base_key}.{}", category.as_suffix());
    let fallback_other = format!("{base_key}.{}", PluralCategory::Other.as_suffix());
    let raw = lookup_exact(resolved_tag, &key)
        .or_else(|| lookup_exact(resolved_tag, &fallback_other))
        .unwrap_or(base_key);

    #[cfg(debug_assertions)]
    let template = if locale.is_pseudo() {
        pseudo_transform(locale, raw)
    } else {
        raw.to_string()
    };
    #[cfg(not(debug_assertions))]
    let template = raw.to_string();

    let count_str = count.to_string();
    let mut all_args: Vec<(&str, &str)> = Vec::with_capacity(extra_args.len().saturating_add(1));
    all_args.push(("count", &count_str));
    all_args.extend_from_slice(extra_args);
    format_template(locale, &template, &all_args)
}
