use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn extract_placeholders(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find("%{") {
        let after = rest.get(pos + 2..).unwrap_or("");
        if let Some(end) = after.find('}') {
            let name = after.get(..end).unwrap_or("");
            if !name.is_empty() {
                out.insert(name.to_string());
            }
            rest = after.get(end + 1..).unwrap_or("");
        } else {
            break;
        }
    }
    out
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        let cp = ch as u32;
        (0x3000..=0x30ff).contains(&cp) || (0x3400..=0x9fff).contains(&cp) || (0xff00..=0xffef).contains(&cp)
    })
}

#[test]
fn bcp47_resolution_matches_ramflux_rules() {
    assert_eq!(resolve("en"), LocaleId::En);
    assert_eq!(resolve("en_US.UTF-8"), LocaleId::En);
    assert_eq!(resolve("C"), LocaleId::En);
    assert_eq!(resolve("POSIX"), LocaleId::En);
    assert_eq!(resolve("zh_CN.UTF-8"), LocaleId::ZhCn);
    assert_eq!(resolve("zh-Hans"), LocaleId::ZhCn);
    assert_eq!(resolve("zh-SG"), LocaleId::ZhCn);
    assert_eq!(resolve("zh"), LocaleId::ZhCn);
    assert_eq!(resolve("zh-TW"), LocaleId::ZhTw);
    assert_eq!(resolve("zh_HK.UTF-8"), LocaleId::ZhTw);
    assert_eq!(resolve("zh-Hant"), LocaleId::ZhTw);
    assert_eq!(resolve("zh-MO"), LocaleId::ZhTw);
    assert_eq!(resolve("pt-PT"), LocaleId::PtBr);
    assert_eq!(resolve("ar-EG"), LocaleId::Ar);
    assert_eq!(resolve("ja_JP.UTF-8"), LocaleId::Ja);
    assert_eq!(resolve("ko_KR.UTF-8"), LocaleId::Ko);
    assert_eq!(resolve("ru_RU.UTF-8"), LocaleId::Ru);
    assert_eq!(resolve("xx-YY"), LocaleId::En);
    assert_eq!(parse_selection("auto"), Some(LocaleSelection::FollowSystem));
    assert_eq!(
        parse_selection("zh-CN"),
        Some(LocaleSelection::Explicit(LocaleId::ZhCn))
    );
    assert_eq!(parse_selection("unknown-xyz"), None);
}

#[test]
fn cldr_plural_rules_cover_shipped_languages() {
    assert_eq!(plural::select_category(LocaleId::En, 1), plural::PluralCategory::One);
    assert_eq!(plural::select_category(LocaleId::En, 2), plural::PluralCategory::Other);
    assert_eq!(
        plural::select_category(LocaleId::ZhCn, 1),
        plural::PluralCategory::Other
    );
    assert_eq!(plural::select_category(LocaleId::Ru, 1), plural::PluralCategory::One);
    assert_eq!(plural::select_category(LocaleId::Ru, 2), plural::PluralCategory::Few);
    assert_eq!(plural::select_category(LocaleId::Ru, 5), plural::PluralCategory::Many);
    assert_eq!(plural::select_category(LocaleId::Ru, 11), plural::PluralCategory::Many);
    assert_eq!(plural::select_category(LocaleId::Ar, 0), plural::PluralCategory::Zero);
    assert_eq!(plural::select_category(LocaleId::Ar, 1), plural::PluralCategory::One);
    assert_eq!(plural::select_category(LocaleId::Ar, 2), plural::PluralCategory::Two);
    assert_eq!(plural::select_category(LocaleId::Ar, 5), plural::PluralCategory::Few);
    assert_eq!(plural::select_category(LocaleId::Ar, 20), plural::PluralCategory::Many);
    assert_eq!(
        plural::select_category(LocaleId::Ar, 100),
        plural::PluralCategory::Other
    );
}

#[test]
fn bidi_argument_isolates_controls_and_rtl_only() {
    assert_eq!(bidi::argument("plain-id", LocaleId::En), "plain-id");
    let isolated_rtl = bidi::argument("plain-id", LocaleId::Ar);
    assert!(isolated_rtl.starts_with('\u{2068}') && isolated_rtl.ends_with('\u{2069}'));
    let stripped = bidi::argument("abc\u{202E}def", LocaleId::En);
    assert!(!stripped.contains('\u{202E}'));
    assert!(stripped.starts_with('\u{2068}') && stripped.ends_with('\u{2069}'));
}

#[test]
fn shipped_catalogues_are_complete_canonical_and_placeholder_safe() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/cli");
    let en_path = dir.join("en.json");
    let en_raw = std::fs::read_to_string(&en_path).expect("read en.json");
    let en_map: BTreeMap<String, Option<String>> = serde_json::from_str(&en_raw).expect("parse en.json");
    assert!(!en_map.is_empty(), "en.json must not be empty");

    // English must have zero nulls, zero empty strings, and zero CJK outside endonyms.
    for (key, value) in &en_map {
        let text = value
            .as_deref()
            .unwrap_or_else(|| panic!("en.json key `{key}` must not be null"));
        assert!(!text.trim().is_empty(), "en.json key `{key}` must not be empty");
        if !key.starts_with("locale.name.") {
            assert!(!contains_cjk(text), "en.json key `{key}` must not contain CJK");
        }
    }

    // Shipped tags must match exact JSON files in locales/cli.
    let expected_files: BTreeSet<String> = SHIPPED.iter().map(|m| format!("{}.json", m.tag)).collect();
    let actual_files: BTreeSet<String> = std::fs::read_dir(&dir)
        .expect("read locales/cli")
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    assert_eq!(actual_files, expected_files, "locales/cli files must match SHIPPED");

    let en_keys: BTreeSet<&String> = en_map.keys().collect();
    for meta in SHIPPED {
        let path = dir.join(format!("{}.json", meta.tag));
        let raw = std::fs::read_to_string(&path).expect("read locale catalogue");
        let map: BTreeMap<String, Option<String>> = serde_json::from_str(&raw).expect("parse locale catalogue");
        let keys: BTreeSet<&String> = map.keys().collect();
        assert_eq!(keys, en_keys, "locale `{}` keys must match en.json exactly", meta.tag);

        for (key, val) in &map {
            if meta.id == LocaleId::ZhCn {
                let text = val
                    .as_deref()
                    .unwrap_or_else(|| panic!("zh-CN.json key `{key}` must be translated"));
                assert!(!text.trim().is_empty(), "zh-CN.json key `{key}` must not be empty");
            }
            if let Some(text) = val.as_deref() {
                assert!(
                    !text.trim().is_empty(),
                    "locale `{}` key `{key}` must be null or non-empty",
                    meta.tag
                );
                let en_text = en_map.get(key).and_then(Option::as_deref).unwrap_or("");
                assert_eq!(
                    extract_placeholders(text),
                    extract_placeholders(en_text),
                    "locale `{}` key `{key}` placeholders differ from en.json",
                    meta.tag
                );
            }
        }
    }
}

#[test]
fn locale_persistence_roundtrip() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    save_to_state_dir(tmp.path(), LocaleSelection::Explicit(LocaleId::ZhCn)).expect("save zh-CN");
    let raw = std::fs::read_to_string(locale_file_path(tmp.path())).expect("read locale file");
    assert_eq!(parse_selection(&raw), Some(LocaleSelection::Explicit(LocaleId::ZhCn)));

    save_to_state_dir(tmp.path(), LocaleSelection::FollowSystem).expect("save auto");
    let raw = std::fs::read_to_string(locale_file_path(tmp.path())).expect("read locale file");
    assert_eq!(parse_selection(&raw), Some(LocaleSelection::FollowSystem));
}

#[cfg(debug_assertions)]
#[test]
fn pseudo_locales_transform_and_preserve_placeholders() {
    let rendered = catalog::lookup_args(LocaleId::EnXa, "chat.lang.current", &[("locale", "en-XA")]);
    assert!(rendered.starts_with('[') && rendered.ends_with(']'), "{rendered}");
    assert!(rendered.contains("en-XA"), "{rendered}");
}
