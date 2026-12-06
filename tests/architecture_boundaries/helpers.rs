use super::loop_requests::is_identifier_byte;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
include!("../support/cfg_test_scan.rs");

/// Heading of the changelog section that records the removals of the current release.
pub(super) const RELEASE_CHANGELOG_HEADING: &str = "## [0.9.0]";

pub(super) fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display())) {
        let path = entry.expect("read directory entry").path();
        if path.is_dir() {
            collect_rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

thread_local! {
    /// Source files a guard-of-guards probe plants for the current test thread
    /// only, as `(relative path, full text)`: a planted path is walked by
    /// `rust_source_files` and read by `read_source` instead of the disk file.
    /// Empty outside `every_tree_scanner_catches_a_planted_violation`.
    pub(super) static PLANTED_SOURCES: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn rust_source_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_rust_files(&repository_root().join("src"), &mut files);
    PLANTED_SOURCES.with_borrow(|planted| {
        for (relative, _) in planted {
            let path = repository_root().join(relative);
            if !files.contains(&path) {
                files.push(path);
            }
        }
    });
    files.retain(|path| {
        ![
            "src/config/secret_paths/tests/registry_and_encryption.rs",
            "src/config/secret_paths/tests/redaction_and_debug.rs",
            "src/agent/entry/turn_proof.rs",
            "src/agent/entry/execution.rs",
            "src/memory/sqlite/recall/write_and_index.rs",
            "src/memory/sqlite/recall/query_and_forget.rs",
            "src/config/generation/manager.rs",
            "src/config/generation/tests.rs",
            "src/chat/provider_turns/finalization.rs",
            "src/chat/provider_turns/workers.rs",
            "src/gateway/api/sessions/handlers.rs",
            "src/gateway/api/sessions/message_submission.rs",
            "src/gateway/api/sessions/inline_tests.rs",
            "src/chat/tests/p3_directional_switch_tests/queue_and_admission.rs",
            "src/chat/tests/p3_directional_switch_tests/finalizer_ordering.rs",
            "src/chat/tests/p3_directional_switch_tests/rollback_and_notices.rs",
            "src/main/cli.rs",
            "src/main/dispatch.rs",
            "src/main/auth.rs",
            "src/chat/run/event_pump.rs",
            "src/chat/run/commands.rs",
            "src/chat/run/provider_turn.rs",
            "src/doctor/implementation/diagnostics.rs",
            "src/doctor/implementation/config_and_daemon.rs",
            "src/doctor/tests/diagnostics.rs",
            "src/doctor/tests/process_and_redaction.rs",
            "src/gateway/implementation/state.rs",
            "src/gateway/implementation/server.rs",
            "src/gateway/implementation/webhooks.rs",
            "src/gateway/api/sessions/tests/targeting/routing_and_uploads.rs",
            "src/gateway/api/sessions/tests/targeting/scope_stamps.rs",
            "src/chat/sessions/assignment/client.rs",
            "src/chat/sessions/assignment/tests.rs",
            "src/memory/sqlite/events/queries.rs",
            "src/memory/sqlite/events/store.rs",
            "src/memory/sqlite/events/snapshot_hold.rs",
            "src/memory/sqlite/tests/mailbox/delivery_and_ordering.rs",
            "src/memory/sqlite/tests/mailbox/routing_and_workers.rs",
            "src/memory/sqlite/tests/mailbox/fencing_and_errors.rs",
            "src/memory/sqlite/tests/mailbox/pending_erase.rs",
            "src/tools/execution/contracts.rs",
            "src/tools/execution/service.rs",
            "src/tools/execution/pipeline.rs",
            "src/tools/capability/catalog/registry.rs",
            "src/tools/capability/catalog/tests.rs",
            "src/tools/delegate/tests/dispatch_and_lineage.rs",
            "src/tools/delegate/tests/agentic_and_overrides.rs",
        ]
        .contains(&relative_path(path).as_str())
    });
    files.sort();
    files
}

/// The text of a source file the scanners walk: the planted text for a probe
/// path on this thread, otherwise the file on disk.
pub(super) fn read_source(path: &Path) -> String {
    let relative = relative_path(path);
    let planted = PLANTED_SOURCES.with_borrow(|planted| {
        planted
            .iter()
            .find(|(planted_path, _)| *planted_path == relative)
            .map(|(_, text)| text.clone())
    });
    let mut source =
        planted.unwrap_or_else(|| fs::read_to_string(path).unwrap_or_else(|error| panic!("read {relative}: {error}")));
    for (owner, included) in [
        ("src/config/secret_paths/tests.rs", "tests/registry_and_encryption.rs"),
        ("src/config/secret_paths/tests.rs", "tests/redaction_and_debug.rs"),
        ("src/config/generation.rs", "generation/manager.rs"),
        ("src/config/generation.rs", "generation/tests.rs"),
        ("src/chat/provider_turns.rs", "provider_turns/finalization.rs"),
        ("src/chat/provider_turns.rs", "provider_turns/workers.rs"),
        ("src/gateway/api/sessions.rs", "sessions/handlers.rs"),
        ("src/gateway/api/sessions.rs", "sessions/message_submission.rs"),
        ("src/gateway/api/sessions.rs", "sessions/inline_tests.rs"),
        (
            "src/chat/tests/p3_directional_switch_tests.rs",
            "p3_directional_switch_tests/queue_and_admission.rs",
        ),
        (
            "src/chat/tests/p3_directional_switch_tests.rs",
            "p3_directional_switch_tests/finalizer_ordering.rs",
        ),
        (
            "src/chat/tests/p3_directional_switch_tests.rs",
            "p3_directional_switch_tests/rollback_and_notices.rs",
        ),
        ("src/main.rs", "main/cli.rs"),
        ("src/main.rs", "main/dispatch.rs"),
        ("src/main.rs", "main/auth.rs"),
        ("src/chat/run.rs", "run/event_pump.rs"),
        ("src/chat/run.rs", "run/commands.rs"),
        ("src/chat/run.rs", "run/provider_turn.rs"),
        ("src/doctor/mod.rs", "implementation/diagnostics.rs"),
        ("src/doctor/mod.rs", "implementation/config_and_daemon.rs"),
        ("src/doctor/tests.rs", "tests/diagnostics.rs"),
        ("src/doctor/tests.rs", "tests/process_and_redaction.rs"),
        ("src/gateway/mod.rs", "implementation/state.rs"),
        ("src/gateway/mod.rs", "implementation/server.rs"),
        ("src/gateway/mod.rs", "implementation/webhooks.rs"),
        (
            "src/gateway/api/sessions/tests/targeting.rs",
            "targeting/routing_and_uploads.rs",
        ),
        (
            "src/gateway/api/sessions/tests/targeting.rs",
            "targeting/scope_stamps.rs",
        ),
        ("src/chat/sessions/assignment.rs", "assignment/client.rs"),
        ("src/chat/sessions/assignment.rs", "assignment/tests.rs"),
        ("src/memory/sqlite/events.rs", "events/queries.rs"),
        ("src/memory/sqlite/events.rs", "events/store.rs"),
        ("src/memory/sqlite/events.rs", "events/snapshot_hold.rs"),
        ("src/memory/sqlite/tests/mailbox.rs", "mailbox/delivery_and_ordering.rs"),
        ("src/memory/sqlite/tests/mailbox.rs", "mailbox/routing_and_workers.rs"),
        ("src/memory/sqlite/tests/mailbox.rs", "mailbox/fencing_and_errors.rs"),
        ("src/memory/sqlite/tests/mailbox.rs", "mailbox/pending_erase.rs"),
        ("src/memory/sqlite/recall.rs", "recall/write_and_index.rs"),
        ("src/memory/sqlite/recall.rs", "recall/query_and_forget.rs"),
        ("src/agent/entry.rs", "entry/turn_proof.rs"),
        ("src/agent/entry.rs", "entry/execution.rs"),
        ("src/runtime/manage_cli.rs", "manage_cli/commands.rs"),
        ("src/runtime/manage_cli.rs", "manage_cli/config_and_history.rs"),
        ("src/tools/execution.rs", "execution/contracts.rs"),
        ("src/tools/execution.rs", "execution/service.rs"),
        ("src/tools/execution.rs", "execution/pipeline.rs"),
        ("src/tools/capability/catalog.rs", "catalog/registry.rs"),
        ("src/tools/capability/catalog.rs", "catalog/tests.rs"),
        ("src/tools/delegate/tests.rs", "tests/dispatch_and_lineage.rs"),
        ("src/tools/delegate/tests.rs", "tests/agentic_and_overrides.rs"),
    ] {
        if relative == owner {
            let included_path = path.parent().expect("source directory").join(included);
            source = source.replace(&format!("include!(\"{included}\")"), &read_source(&included_path));
        }
    }
    source
}

/// Every Rust file the repository owns: the crate sources and the integration
/// tests.
pub(super) fn rust_source_and_test_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_rust_files(&repository_root().join("src"), &mut files);
    collect_rust_files(&repository_root().join("tests"), &mut files);
    files.retain(|path| {
        ![
            "src/config/secret_paths/tests/registry_and_encryption.rs",
            "src/config/secret_paths/tests/redaction_and_debug.rs",
            "src/agent/entry/turn_proof.rs",
            "src/agent/entry/execution.rs",
            "src/memory/sqlite/recall/write_and_index.rs",
            "src/memory/sqlite/recall/query_and_forget.rs",
            "src/config/generation/manager.rs",
            "src/config/generation/tests.rs",
            "src/chat/provider_turns/finalization.rs",
            "src/chat/provider_turns/workers.rs",
            "src/gateway/api/sessions/handlers.rs",
            "src/gateway/api/sessions/message_submission.rs",
            "src/gateway/api/sessions/inline_tests.rs",
            "src/chat/tests/p3_directional_switch_tests/queue_and_admission.rs",
            "src/chat/tests/p3_directional_switch_tests/finalizer_ordering.rs",
            "src/chat/tests/p3_directional_switch_tests/rollback_and_notices.rs",
            "src/main/cli.rs",
            "src/main/dispatch.rs",
            "src/main/auth.rs",
            "src/chat/run/event_pump.rs",
            "src/chat/run/commands.rs",
            "src/chat/run/provider_turn.rs",
            "src/doctor/implementation/diagnostics.rs",
            "src/doctor/implementation/config_and_daemon.rs",
            "src/doctor/tests/diagnostics.rs",
            "src/doctor/tests/process_and_redaction.rs",
            "src/gateway/implementation/state.rs",
            "src/gateway/implementation/server.rs",
            "src/gateway/implementation/webhooks.rs",
            "src/gateway/api/sessions/tests/targeting/routing_and_uploads.rs",
            "src/gateway/api/sessions/tests/targeting/scope_stamps.rs",
            "src/chat/sessions/assignment/client.rs",
            "src/chat/sessions/assignment/tests.rs",
            "src/memory/sqlite/events/queries.rs",
            "src/memory/sqlite/events/store.rs",
            "src/memory/sqlite/events/snapshot_hold.rs",
            "src/memory/sqlite/tests/mailbox/delivery_and_ordering.rs",
            "src/memory/sqlite/tests/mailbox/routing_and_workers.rs",
            "src/memory/sqlite/tests/mailbox/fencing_and_errors.rs",
            "src/memory/sqlite/tests/mailbox/pending_erase.rs",
            "src/tools/execution/contracts.rs",
            "src/tools/execution/service.rs",
            "src/tools/execution/pipeline.rs",
            "src/tools/capability/catalog/registry.rs",
            "src/tools/capability/catalog/tests.rs",
            "src/tools/delegate/tests/dispatch_and_lineage.rs",
            "src/tools/delegate/tests/agentic_and_overrides.rs",
        ]
        .contains(&relative_path(path).as_str())
    });
    files.sort();
    files
}

pub(super) fn relative_path(path: &Path) -> String {
    path.strip_prefix(repository_root())
        .expect("source path must be inside repository")
        .to_string_lossy()
        .replace('\\', "/")
}

pub(super) fn normalize_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn enclosing_function(lines: &[&str], line_index: usize) -> String {
    for line in lines[..=line_index].iter().rev() {
        let Some(fn_offset) = line.find("fn ") else {
            continue;
        };
        let name = line[fn_offset + 3..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .collect::<String>();
        if !name.is_empty() {
            return name;
        }
    }
    "<module>".to_string()
}

pub(super) fn function_body(source: &str, name: &str) -> String {
    let needle = format!("fn {name}(");
    let start = source
        .find(&needle)
        .unwrap_or_else(|| panic!("missing production function {name}"));
    let body_start = source[start..].find('{').map_or_else(
        || panic!("missing body for production function {name}"),
        |offset| start + offset,
    );
    let mut depth = 0usize;
    for (offset, character) in source[body_start..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1).expect("function brace depth underflow");
                if depth == 0 {
                    return source[start..=body_start + offset].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated production function {name}")
}

pub(super) fn assert_inventory(boundary: &str, actual: Vec<String>, expected: &[&str]) {
    let mut actual = actual;
    actual.sort();
    let mut expected = expected.iter().map(ToString::to_string).collect::<Vec<_>>();
    expected.sort();
    assert_eq!(
        actual, expected,
        "{boundary} changed. New entries must be routed through the approved architecture; intentional exceptions require architecture review and an explicit allowlist update"
    );
}

pub(super) fn top_level_modules(source: &str) -> BTreeSet<String> {
    source
        .lines()
        .filter_map(|line| {
            if line != line.trim_start() {
                return None;
            }
            let line = line.trim();
            let module = line
                .strip_prefix("mod ")
                .or_else(|| line.strip_prefix("pub mod "))
                .or_else(|| line.strip_prefix("pub(crate) mod "))?;
            module
                .strip_suffix(';')
                .filter(|name| {
                    name.chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
                })
                .map(ToString::to_string)
        })
        .collect()
}

/// The production part of a source file for the configuration-write guard:
/// every `#[cfg(test)]` *module* blanked wherever it is (an inline
/// `mod tests { .. }`, a brace-less `mod x;` declaration, one in the middle of
/// the file), and nothing for a test-only file. Other `#[cfg(test)]` items
/// still count, because the pinned write counts below were taken that way.
/// Positions and lines are kept, so nothing after a test module is lost.
pub(super) fn production_part(source: &str) -> String {
    if is_test_only_file(source) {
        return String::new();
    }
    let masked: Vec<char> = blank_comments_and_literals(source).chars().collect();
    let modules = cfg_test_ranges(source)
        .into_iter()
        .filter(|range| {
            // Past the attributes and the visibility, the construct is `mod`.
            let mut cursor = range.start;
            loop {
                while cursor < masked.len() && masked[cursor].is_whitespace() {
                    cursor += 1;
                }
                if cursor + 1 < masked.len() && masked[cursor] == '#' && masked[cursor + 1] == '[' {
                    cursor = close_of_group(&masked, cursor + 1);
                } else {
                    break;
                }
            }
            let (mut word, mut after) = masked_word_at(&masked, cursor);
            if word == "pub" {
                while after < masked.len() && masked[after].is_whitespace() {
                    after += 1;
                }
                if after < masked.len() && masked[after] == '(' {
                    after = close_of_group(&masked, after);
                }
                (word, _) = masked_word_at(&masked, after);
            }
            word == "mod"
        })
        .collect::<Vec<_>>();
    blank_ranges(source, &modules)
}

/// Read the integration target and every module declared by its thin root.
/// Keeping the declarations as the inventory makes a newly wired guard part of
/// the metaguard without maintaining a second list of architecture files.
pub(super) fn architecture_guard_source() -> String {
    let root = repository_root().join("tests/architecture_boundaries/main.rs");
    let raw = fs::read_to_string(root).expect("read tests/architecture_boundaries/main.rs");
    assert!(!raw.trim().is_empty(), "architecture test root must not be empty");
    let modules = top_level_modules(&raw);
    assert!(
        !modules.is_empty(),
        "architecture test root must declare its guard modules"
    );
    let mut source = raw;
    for module in modules {
        let relative = format!("tests/architecture_boundaries/{module}.rs");
        let child = fs::read_to_string(repository_root().join(&relative))
            .unwrap_or_else(|error| panic!("read {relative}: {error}"));
        assert!(
            !child.trim().is_empty(),
            "architecture guard module {relative} must not be empty"
        );
        source.push('\n');
        source.push_str(&child);
    }
    source
}

/// The memo in front of the blanker and the stripper returns exactly what the
/// computation returns, for every file of the tree, on a miss and on a hit.
#[test]
fn the_strip_memo_returns_the_exact_computation() {
    for path in rust_source_files() {
        let source = read_source(&path);
        let blanked = blank_comments_and_literals_uncached(&source);
        let stripped = if is_test_only_file(&source) {
            String::new()
        } else {
            blank_ranges(&source, &cfg_test_ranges(&source))
        };
        for _ in 0..2 {
            assert_eq!(
                blank_comments_and_literals(&source),
                blanked,
                "{}",
                relative_path(&path)
            );
            assert_eq!(strip_cfg_test_items(&source), stripped, "{}", relative_path(&path));
        }
    }
    let edited = "fn a() {}\n#[cfg(test)]\nfn b() {}\n";
    assert_ne!(
        strip_cfg_test_items(edited),
        strip_cfg_test_items("fn a() {}\nfn b() {}\n")
    );
}

// ---------------------------------------------------------------------------
// Open Causal Decision Plane: decision protocol guards (CDP-01; SP-CDP-C 3.4)
// ---------------------------------------------------------------------------

/// Locate a top-level method inside its exact impl, ignoring literal/comment braces.
pub(super) fn impl_method_body(source: &str, implementation: &str, name: &str) -> String {
    let masked = blank_comments_and_literals(source);
    let start_byte = masked
        .match_indices(implementation)
        .find_map(|(offset, _)| {
            masked[offset + implementation.len()..]
                .trim_start()
                .starts_with('{')
                .then_some(offset)
        })
        .unwrap_or_else(|| panic!("missing {implementation}"));
    let chars: Vec<char> = masked.chars().collect();
    let start = masked[..start_byte].chars().count();
    let open = (start..chars.len())
        .find(|index| chars[*index] == '{')
        .expect("impl body");
    let close = close_of_group(&chars, open);
    let needle: Vec<char> = format!("fn {name}(").chars().collect();
    let mut depth = 0usize;
    let method_start = (open..close)
        .find(|index| {
            match chars[*index] {
                '{' => depth += 1,
                '}' => depth = depth.checked_sub(1).expect("impl brace depth"),
                _ => {}
            }
            depth == 1
                && chars
                    .get(*index..*index + needle.len())
                    .is_some_and(|text| text == needle.as_slice())
        })
        .unwrap_or_else(|| panic!("missing {implementation}::{name}"));
    let method_open = (method_start..close)
        .find(|index| chars[*index] == '{')
        .expect("method body");
    let method_close = close_of_group(&chars, method_open);
    let original: Vec<char> = source.chars().collect();
    original[method_start..method_close].iter().collect()
}

#[test]
fn impl_method_lookup_stays_inside_the_exact_impl_and_method_scope() {
    let source = r#"
impl PreparedInputOther { fn new() { prefix_constructor(); } }
impl PreparedInput {
    fn before() { fn new() { nested_constructor(); } }
    fn new() { let brace = "}"; /* { */ intended_constructor(); }
}
"#;
    let method = impl_method_body(source, "impl PreparedInput", "new");
    assert!(method.contains("intended_constructor()"), "{method}");
    assert!(!method.contains("prefix_constructor()"), "{method}");
    assert!(!method.contains("nested_constructor()"), "{method}");
}

/// The source files that are test code because every `mod` declaration that
/// loads them is `#[cfg(test)]` (INT-2B a48). A file whose own first line is
/// `#![cfg(test)]` is test code by [`is_test_only_file`]; this covers the
/// test modules that carry no marker, such as `#[cfg(test)] mod x_tests;`
/// and `#[cfg(test)] #[path = "turn_tests/x.rs"] mod x;`. It replaces a
/// file-name rule (`ends_with("tests.rs")`), which also skipped production
/// files such as `contests.rs`. A file no declaration loads is production.
pub(super) fn test_module_files() -> BTreeSet<String> {
    let files: Vec<(String, String)> = rust_source_files()
        .iter()
        .map(|path| (relative_path(path), read_source(path)))
        .collect();
    test_module_files_of(&files)
}

/// [`test_module_files`] over explicit `(relative path, source)` pairs.
///
/// All offsets are character indices: `blank_comments_and_literals` and
/// `strip_cfg_test_items` keep character positions, not byte positions, so
/// the raw text (for the `#[path]` literal), the masked text and the
/// production text are read at the same character index (INT-2B B4f L-4).
pub(super) fn test_module_files_of(files: &[(String, String)]) -> BTreeSet<String> {
    // Keep loader edges until classification: an ordinary declaration in a
    // test-only parent cannot turn its child into production. Conversely, a
    // second production loader must keep a shared child in the inventory.
    let mut edges = Vec::new();
    let mut test_only = BTreeSet::new();
    for (relative, raw_text) in files {
        let loaders = file_module_loaders(relative, raw_text);
        if loaders.test_only {
            test_only.insert(relative.clone());
        }
        edges.extend(loaders.edges.iter().cloned());
    }
    loop {
        let before = test_only.clone();
        let mut production_loaded = BTreeSet::new();
        let mut test_loaded = BTreeSet::new();
        for (parent, child, locally_test_only) in &edges {
            if *locally_test_only || test_only.contains(parent) {
                test_loaded.insert(child.clone());
            } else {
                production_loaded.insert(child.clone());
            }
        }
        test_only.extend(test_loaded.difference(&production_loaded).cloned());
        if test_only == before {
            return test_only;
        }
    }
}

/// What [`test_module_files_of`] reads from one file: whether the file is
/// test-only by its own marker, and the `(parent, child, locally test-only)`
/// loader edges its `mod` declarations make.
struct FileModuleLoaders {
    test_only: bool,
    edges: Vec<(String, String, bool)>,
}

/// Per-file results of [`file_module_loaders`], shared by every thread of the
/// process: every tree scanner, and every scenario of every planted-violation
/// probe, classifies the same disk files again. An entry is found by the
/// relative path and a hash of the text and returned only when the stored
/// text is byte-identical, so a memo hit is always the exact result.
type LoaderMemo =
    std::collections::HashMap<(String, u64), Vec<(std::sync::Arc<str>, std::sync::Arc<FileModuleLoaders>)>>;

static LOADER_MEMO: std::sync::LazyLock<parking_lot::Mutex<LoaderMemo>> = std::sync::LazyLock::new(Default::default);

/// The loader edges and the test-only marker of the file `relative` with text
/// `raw_text` (memoized in [`LOADER_MEMO`]).
fn file_module_loaders(relative: &str, raw_text: &str) -> std::sync::Arc<FileModuleLoaders> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw_text.hash(&mut hasher);
    let key = (relative.to_string(), hasher.finish());
    let hit = LOADER_MEMO.lock().get(&key).and_then(|entries| {
        entries
            .iter()
            .find(|(stored, _)| stored.as_ref() == raw_text)
            .map(|(_, loaders)| std::sync::Arc::clone(loaders))
    });
    if let Some(loaders) = hit {
        return loaders;
    }
    let raw: Vec<char> = raw_text.chars().collect();
    let masked_text = blank_comments_and_literals(raw_text);
    let masked: Vec<char> = masked_text.chars().collect();
    let production: Vec<char> = strip_cfg_test_items(&masked_text).chars().collect();
    let dir = relative.rsplit_once('/').map_or("", |(dir, _)| dir);
    let file = relative.rsplit('/').next().unwrap_or_default();
    let module_dir = if matches!(file, "mod.rs" | "lib.rs" | "main.rs") {
        dir.to_string()
    } else {
        format!("{dir}/{}", file.trim_end_matches(".rs"))
    };
    let mut edges = Vec::new();
    collect_module_loaders(
        relative,
        &raw,
        &masked,
        &production,
        0,
        masked.len(),
        &module_dir,
        dir,
        &mut edges,
    );
    let loaders = std::sync::Arc::new(FileModuleLoaders {
        test_only: is_test_only_file(raw_text),
        edges,
    });
    LOADER_MEMO
        .lock()
        .entry(key)
        .or_default()
        .push((std::sync::Arc::from(raw_text), std::sync::Arc::clone(&loaders)));
    loaders
}

/// The production source files: every file under `src/` that
/// [`test_module_files`] does not classify as test code, that is, neither
/// `#![cfg(test)]` nor loaded only by `#[cfg(test)]` module declarations.
/// Every scanner that checks production behaviour walks this list, so a test
/// module moved into its own file (`#[cfg(test)] mod tests;`) stays test code.
/// A scanner that deliberately inventories tests as well uses
/// [`rust_source_files`] and is declared in `TEST_INCLUSIVE_TREE_SCANNERS`.
///
/// Callers that also need the per-file classification of a subset must keep
/// the full list: [`test_module_files_of`] reads loader edges from every file.
pub(super) fn production_source_files() -> Vec<PathBuf> {
    let test_modules = test_module_files();
    rust_source_files()
        .into_iter()
        .filter(|path| !test_modules.contains(&relative_path(path)))
        .collect()
}

/// Resolve declarations in their actual inline module namespace. In
/// `host.rs`, `mod tests { mod child; }` loads `host/tests/child.rs`, not
/// `host/child.rs`. A #[path] at file scope is relative to the containing
/// file; inside an inline module it is relative to that module's directory.
#[allow(clippy::too_many_arguments)]
fn collect_module_loaders(
    parent: &str,
    raw: &[char],
    masked: &[char],
    production: &[char],
    begin: usize,
    end: usize,
    module_dir: &str,
    path_dir: &str,
    edges: &mut Vec<(String, String, bool)>,
) {
    let keyword = ['m', 'o', 'd'];
    let mut start = begin;
    while start < end {
        if !masked[start..end].starts_with(&keyword)
            || (start > 0 && is_ident_char(masked[start - 1]))
            || !masked
                .get(start + keyword.len())
                .is_some_and(|character| character.is_whitespace())
        {
            start += 1;
            continue;
        }
        let mut cursor = start + keyword.len();
        while masked.get(cursor).is_some_and(|character| character.is_whitespace()) {
            cursor += 1;
        }
        // Rust raw identifiers name the same module/file as the identifier
        // without `r#`; omitting a production raw loader could hide a child.
        if masked.get(cursor..cursor + 2) == Some(&['r', '#']) {
            cursor += 2;
        }
        let name_start = cursor;
        while masked.get(cursor).copied().is_some_and(is_ident_char) {
            cursor += 1;
        }
        let name: String = masked[name_start..cursor].iter().collect();
        while masked.get(cursor).is_some_and(|character| character.is_whitespace()) {
            cursor += 1;
        }
        assert!(
            !name.is_empty() && matches!(masked.get(cursor), Some(';' | '{')),
            "{parent}: unsupported module identifier or declaration; cannot prove test-only reachability"
        );
        let attributes_start = masked[..start]
            .iter()
            .rposition(|character| matches!(character, ';' | '}' | '{'))
            .map_or(0, |index| index + 1);
        let explicit_path = module_path_attribute(raw, masked, attributes_start, start);
        if masked.get(cursor) == Some(&'{') {
            let close = close_of_group(masked, cursor).min(end);
            let inline_dir = match &explicit_path {
                Ok(Some(path)) => resolve_module_path(parent, path_dir, path),
                Ok(None) => format!("{module_dir}/{name}"),
                Err(()) => panic!("{parent}: unsupported inline module path; cannot prove test-only reachability"),
            };
            collect_module_loaders(
                parent,
                raw,
                masked,
                production,
                cursor + 1,
                close.saturating_sub(1),
                &inline_dir,
                &inline_dir,
                edges,
            );
            start = close;
            continue;
        }
        if masked.get(cursor) != Some(&';') {
            start += 1;
            continue;
        }
        let target = match explicit_path {
            Ok(Some(path)) => vec![resolve_module_path(parent, path_dir, &path)],
            Ok(None) => vec![format!("{module_dir}/{name}.rs"), format!("{module_dir}/{name}/mod.rs")],
            // A skipped unknown production loader could hide a mixed-load
            // child. Require review instead of granting any exemption.
            Err(()) => panic!("{parent}: unsupported module path; cannot prove test-only reachability"),
        };
        let locally_test_only = production.get(start..start + keyword.len()) != Some(&keyword[..]);
        for candidate in target {
            edges.push((parent.to_string(), candidate, locally_test_only));
        }
        start = cursor + 1;
    }
}

/// Only repository-relative module paths can establish an exemption. Reject
/// absolute paths and parent traversal beyond the repository; do not silently
/// clip an external loader into an unrelated repository path.
fn resolve_module_path(parent: &str, base: &str, path: &str) -> String {
    assert!(
        !std::path::Path::new(path).is_absolute() && !path.contains('\\'),
        "{parent}: unsupported absolute module path; cannot prove test-only reachability"
    );
    let candidate = format!("{base}/{path}");
    let mut components = Vec::new();
    for component in candidate.split('/') {
        match component {
            "." | "" => {}
            ".." => assert!(
                components.pop().is_some(),
                "{parent}: module path escapes repository; cannot prove test-only reachability"
            ),
            _ => components.push(component),
        }
    }
    components.join("/")
}

/// Read only real path attributes; a matching string or comment is blanked
/// in `masked` and cannot redirect module classification. Unknown attribute
/// path syntax stops the classifier rather than exempting another file.
fn module_path_attribute(raw: &[char], masked: &[char], begin: usize, end: usize) -> Result<Option<String>, ()> {
    let mut cursor = begin;
    let mut explicit_path = None;
    while cursor + 1 < end {
        if masked[cursor] != '#' || masked[cursor + 1] != '[' {
            cursor += 1;
            continue;
        }
        let close = close_of_group(masked, cursor + 1).min(end);
        let (word, mut value) = masked_word_at(masked, cursor + 2);
        if word == "cfg_attr" {
            // A conditional path can load different files in production.
            let attribute: String = masked[cursor..close].iter().collect();
            if attribute.contains("path") {
                return Err(());
            }
        }
        if word == "path" {
            while value < close && masked[value].is_whitespace() {
                value += 1;
            }
            if masked.get(value) != Some(&'=') {
                return Err(());
            }
            value += 1;
            // The literal's characters were blanked, so locate its quote in
            // raw text only after proving the attribute name on masked text.
            while value < close && raw[value].is_whitespace() {
                value += 1;
            }
            if raw.get(value) != Some(&'"') {
                return Err(());
            }
            value += 1;
            let start = value;
            while value < close && raw[value] != '"' {
                if raw[value] == '\\' {
                    return Err(());
                }
                value += 1;
            }
            if value == close {
                return Err(());
            }
            if explicit_path.is_some() {
                return Err(());
            }
            explicit_path = Some(raw[start..value].iter().collect());
        }
        cursor = close;
    }
    Ok(explicit_path)
}

/// Whether the file at `relative` is test code: its own `#![cfg(test)]`
/// marker, or it is loaded only by `#[cfg(test)]` module declarations.
pub(super) fn is_test_code_file(relative: &str, source: &str, test_modules: &BTreeSet<String>) -> bool {
    is_test_only_file(source) || test_modules.contains(relative)
}

/// How often `name` occurs in `text` as a whole identifier.
pub(super) fn identifier_count(text: &str, name: &str) -> usize {
    let mut count = 0;
    let mut search = 0;
    while let Some(found) = text[search..].find(name) {
        let start = search + found;
        search = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[search..].chars().next();
        if !before.is_some_and(is_ident_char) && !after.is_some_and(is_ident_char) {
            count += 1;
        }
    }
    count
}

/// The text of the brace-delimited block that opens at the first `{` at or
/// after `from`, braces included.
pub(super) fn braced_block(text: &str, from: usize) -> Option<&str> {
    let open = from + text[from..].find('{')?;
    let mut depth = 0usize;
    for (offset, character) in text[open..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open..=open + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Where a crate-rooted path in a causal file starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathRoot {
    /// `crate::`, or `super::` in a top-level module file, where it is the
    /// crate root.
    Crate,
    /// `super::super::`: the crate root from a top-level causal file, or the
    /// causal domain itself from a module nested in one.
    Relative,
}

/// Every path a `use` tree or a qualified path names from the crate root,
/// with its root, and with brace groups expanded: `crate::decision::{A, b::C}`
/// gives `decision::A` and `decision::b::C`; a glob gives `...::*`. In
/// `mod.rs`, `super::` is the crate root too (D-066 N-5).
pub(super) fn crate_rooted_paths(production: &str, is_mod_rs: bool) -> Vec<(PathRoot, String)> {
    let mut paths = Vec::new();
    let mut roots = vec![("crate::", PathRoot::Crate), ("super::super::", PathRoot::Relative)];
    if is_mod_rs {
        roots.push(("super::", PathRoot::Crate));
    }
    for (root, kind) in roots {
        let mut search = 0;
        while let Some(found) = production[search..].find(root) {
            let start = search + found;
            search = start + root.len();
            let before = production[..start].chars().next_back();
            if before.is_some_and(|character| character.is_alphanumeric() || character == '_' || character == ':') {
                continue;
            }
            if root == "super::" && production[search..].starts_with("super::") {
                continue;
            }
            let mut found_paths = Vec::new();
            use_tree_paths(production, search, "", &mut found_paths);
            paths.extend(found_paths.into_iter().map(|path| (kind, path)));
        }
    }
    paths
}

/// The paths of the use tree that starts at byte `at`, each prefixed with
/// `prefix`; returns where the tree ends.
fn use_tree_paths(text: &str, at: usize, prefix: &str, paths: &mut Vec<String>) -> usize {
    let bytes = text.as_bytes();
    let skip_space = |mut index: usize| {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        index
    };
    let mut index = skip_space(at);
    if index < bytes.len() && bytes[index] == b'{' {
        index += 1;
        loop {
            index = skip_space(index);
            if index >= bytes.len() {
                return index;
            }
            match bytes[index] {
                b'}' => return index + 1,
                b',' => index += 1,
                _ => {
                    let end = use_tree_paths(text, index, prefix, paths);
                    index = end.max(index + 1);
                }
            }
        }
    }
    if index < bytes.len() && bytes[index] == b'*' {
        paths.push(format!("{prefix}*"));
        return index + 1;
    }
    let start = index;
    while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_') {
        index += 1;
    }
    let segment = &text[start..index];
    if segment.is_empty() {
        paths.push(prefix.to_string());
        return index;
    }
    let path = format!("{prefix}{segment}");
    let after = skip_space(index);
    if text[after..].starts_with("::") {
        return use_tree_paths(text, after + 2, &format!("{path}::"), paths);
    }
    paths.push(path);
    index
}

/// R8: the module-resolving path scanner of the engine boundary (R41) shares
/// this home with `crate_rooted_paths`; it resolves every `super::` chain
/// against the file's own module path.
/// The end of the use tree or path that starts at `text[0]`: the first `;`,
/// `)` or `,`/`}` outside any brace group, or a character that cannot be part
/// of a path (`(`, `<`, `!`, `=`, ...).
fn path_tree_end(text: &str) -> usize {
    let mut depth = 0_usize;
    for (offset, character) in text.char_indices() {
        // A use-tree group opens only after `::`; a `{` after a plain segment
        // is a struct literal or a block (`if x == crate::a::B {`) and ends
        // the path, as does a top-level `}` or `,`.
        let ends_path = match character {
            '{' => depth == 0 && offset > 0 && !text[..offset].ends_with("::"),
            '}' | ',' => depth == 0,
            ':' | '*' => false,
            _ => depth == 0 && !is_ident_char(character),
        };
        if ends_path {
            return offset;
        }
        match character {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

/// Expand a compact use tree (`tools::{execution, capability::catalog}`) into
/// every path it names.
fn expand_tree(prefix: &str, tree: &str, paths: &mut Vec<String>) {
    let Some(open) = tree.find('{') else {
        // Whitespace survives only between two identifiers
        // ([`compact_rust_path_text`]), so an `as` alias follows a space.
        let path = tree.split(' ').next().unwrap_or(tree);
        paths.push(format!("{prefix}{}", path.trim_end_matches("::")));
        return;
    };
    let head = &tree[..open];
    let mut depth = 0_usize;
    let mut start = open + 1;
    let body_end = tree.rfind('}').unwrap_or(tree.len());
    let mut entries = Vec::new();
    for (offset, character) in tree[open + 1..body_end].char_indices() {
        let at = open + 1 + offset;
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                entries.push(&tree[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    entries.push(&tree[start..body_end]);
    for entry in entries.into_iter().filter(|entry| !entry.is_empty()) {
        expand_tree(&format!("{prefix}{head}"), entry, paths);
    }
}

/// The crate-rooted module path of a production file under `src/`.
pub(super) fn module_segments(relative: &str) -> Vec<String> {
    let trimmed = relative.trim_start_matches("src/").trim_end_matches(".rs");
    let mut segments: Vec<String> = trimmed.split('/').map(str::to_owned).collect();
    if segments.last().is_some_and(|last| last == "mod") {
        segments.pop();
    }
    segments
}

/// `text` with whitespace removed except one space between two identifier
/// characters, so `use crate::x` keeps `crate` a separate token (plain
/// removal gives `usecrate::x`, which no longer starts a path).
pub(super) fn compact_rust_path_text(text: &str) -> String {
    let mut compact = String::with_capacity(text.len());
    let mut pending_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && is_ident_char(character) && compact.chars().next_back().is_some_and(is_ident_char) {
            compact.push(' ');
        }
        pending_space = false;
        compact.push(character);
    }
    compact
}

/// Every crate-rooted path named in `compact` ([`compact_rust_path_text`]): explicit
/// `crate::` paths and `super::` chains that climb to the crate root.
pub(super) fn module_resolved_paths(compact: &str, module: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut index = 0;
    while index < compact.len() {
        let rest = &compact[index..];
        let preceded_by_ident = compact[..index].chars().next_back().is_some_and(is_ident_char);
        if !preceded_by_ident && rest.starts_with("crate::") {
            let tree = &rest["crate::".len()..];
            expand_tree("", &tree[..path_tree_end(tree)], &mut paths);
            index += "crate::".len();
            continue;
        }
        if !preceded_by_ident && rest.starts_with("super::") && !compact[..index].ends_with("::") {
            let mut climbs = 0_usize;
            let mut tail = rest;
            while let Some(next) = tail.strip_prefix("super::") {
                climbs += 1;
                tail = next;
            }
            if let Some(remaining) = module.len().checked_sub(climbs) {
                let base = module[..remaining].join("::");
                let prefix = if base.is_empty() {
                    String::new()
                } else {
                    format!("{base}::")
                };
                expand_tree(&prefix, &tail[..path_tree_end(tail)], &mut paths);
            }
            index += "super::".len() * climbs;
            continue;
        }
        index += rest.chars().next().map_or(1, char::len_utf8);
    }
    paths
}

/// Blank comments while retaining strings, including raw strings and URL slashes.
pub(super) fn blank_comments(source: &str) -> String {
    let characters: Vec<char> = source.chars().collect();
    let mut output = characters.clone();
    let length = characters.len();
    let blank = |output: &mut [char], from: usize, to: usize| {
        let end = to.min(length);
        if from >= end {
            return;
        }
        for slot in &mut output[from..end] {
            if *slot != '\n' {
                *slot = ' ';
            }
        }
    };
    let mut index = 0usize;
    while index < length {
        let character = characters[index];
        if character == '/' && index + 1 < length && characters[index + 1] == '/' {
            let mut end = index;
            while end < length && characters[end] != '\n' {
                end += 1;
            }
            blank(&mut output, index, end);
            index = end;
            continue;
        }
        if character == '/' && index + 1 < length && characters[index + 1] == '*' {
            let mut depth = 0usize;
            let mut end = index;
            while end < length {
                if characters[end] == '/' && end + 1 < length && characters[end + 1] == '*' {
                    depth += 1;
                    end += 2;
                    continue;
                }
                if characters[end] == '*' && end + 1 < length && characters[end + 1] == '/' {
                    depth = depth.saturating_sub(1);
                    end += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                end += 1;
            }
            blank(&mut output, index, end);
            index = end;
            continue;
        }
        if character == 'r' || character == 'b' || character == 'c' {
            // Raw strings of every kind: `r"..."`, `r#"..."#`, `br"..."`,
            // `br#"..."#`, `cr"..."`, `cr#"..."#`. The literal is raw when an
            // `r` is in its prefix, whatever letter comes first, so a raw byte
            // or C string ending in a backslash (`br"C:\"`) ends at its quote.
            let mut cursor = index;
            while cursor < length && cursor - index < 2 && matches!(characters[cursor], 'r' | 'b' | 'c') {
                cursor += 1;
            }
            let mut hashes = 0usize;
            while cursor + hashes < length && characters[cursor + hashes] == '#' {
                hashes += 1;
            }
            let quote = cursor + hashes;
            let prefix_is_raw = characters[index..cursor].contains(&'r');
            let raw = cursor > index && quote < length && characters[quote] == '"' && prefix_is_raw;
            let leading_ident = index > 0 && is_ident_char(characters[index - 1]);
            if raw && !leading_ident {
                let mut end = quote + 1;
                loop {
                    if end >= length {
                        break;
                    }
                    if characters[end] == '"' {
                        let mut closing = 0usize;
                        while closing < hashes && end + 1 + closing < length && characters[end + 1 + closing] == '#' {
                            closing += 1;
                        }
                        if closing == hashes {
                            end += 1 + hashes;
                            break;
                        }
                    }
                    end += 1;
                }
                index = end;
                continue;
            }
        }
        if character == '"' {
            let mut end = index + 1;
            while end < length {
                if characters[end] == '\\' {
                    end += 2;
                    continue;
                }
                if characters[end] == '"' {
                    end += 1;
                    break;
                }
                end += 1;
            }
            index = end;
            continue;
        }
        if character == '\'' {
            // A character literal, not a lifetime: `'a'`, `'\n'` or `'\''`.
            let escaped = index + 1 < length && characters[index + 1] == '\\';
            let mut end = index + 1;
            if escaped {
                // Skip the backslash and the escaped character itself (which
                // may be a quote), then find the closing quote.
                end += 2;
                while end < length && characters[end] != '\'' && characters[end] != '\n' && end - index < 12 {
                    end += 1;
                }
            } else {
                end = index + 2;
            }
            if end < length && characters[end] == '\'' {
                index = end + 1;
                continue;
            }
        }
        index += 1;
    }
    output.into_iter().collect()
}

/// Every argument of every `tracing` event macro in `production` as
/// `(offset, field, value)`: `field` is the name of a `name = value` field
/// (empty for a positional argument or the format string), and a shorthand
/// field (`provider,`) has the identifier as both name and value.
pub(super) fn log_macro_arguments(production: &str) -> Vec<(usize, String, String)> {
    let structure = byte_aligned_structure(production);
    let bytes = structure.as_bytes();
    let mut arguments = Vec::new();
    for level in ["trace!(", "debug!(", "info!(", "warn!(", "error!("] {
        let mut search = 0usize;
        while let Some(found) = structure[search..].find(level) {
            let start = search + found;
            search = start + level.len();
            if start > 0 && is_identifier_byte(bytes[start - 1]) {
                continue;
            }
            let open = start + level.len() - 1;
            let mut depth = 0i32;
            let mut segment_start = open + 1;
            for index in open..bytes.len() {
                match bytes[index] {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' | b',' if depth == 1 => {
                        let segment = production[segment_start..index].trim();
                        if !segment.is_empty() {
                            let (field, value) = match segment.split_once('=') {
                                Some((name, value))
                                    if !value.starts_with('=')
                                        && !name.trim().is_empty()
                                        && name.trim().bytes().all(|byte| is_identifier_byte(byte) || byte == b'.') =>
                                {
                                    (name.trim().to_string(), value.trim().to_string())
                                }
                                _ => {
                                    let bare = segment.trim_start_matches(['%', '?']);
                                    if bare.bytes().all(is_identifier_byte) {
                                        (bare.to_string(), bare.to_string())
                                    } else {
                                        (String::new(), segment.to_string())
                                    }
                                }
                            };
                            arguments.push((segment_start, field, value));
                        }
                        segment_start = index + 1;
                        if bytes[index] != b',' {
                            break;
                        }
                    }
                    b')' | b']' | b'}' => depth -= 1,
                    _ => {}
                }
            }
        }
    }
    arguments.sort_by_key(|(offset, _, _)| *offset);
    arguments
}

/// Preserve byte offsets while masking comments and literals. The shared lexer
/// preserves character offsets, so a masked Unicode character needs padding.
pub(super) fn byte_aligned_structure(source: &str) -> String {
    let mut output = String::new();
    for (masked, raw) in blank_comments_and_literals(source).chars().zip(source.chars()) {
        if masked == ' ' {
            for _ in 0..raw.len_utf8() {
                output.push(' ');
            }
        } else {
            output.push(masked);
        }
    }
    output
}

#[test]
fn production_source_files_excludes_modules_loaded_only_under_cfg_test() {
    let parent = "src/zz_probe/parent.rs";
    let child = "src/zz_probe/parent/tests.rs";
    let planted = vec![
        (
            parent.to_string(),
            "#[cfg(test)]\nmod tests;\npub fn production() {}\n".to_string(),
        ),
        (child.to_string(), "#[test]\nfn only_a_test() {}\n".to_string()),
    ];
    let previous = PLANTED_SOURCES.with_borrow_mut(|sources| std::mem::replace(sources, planted));
    let production: Vec<String> = production_source_files()
        .iter()
        .map(|path| relative_path(path))
        .collect();
    PLANTED_SOURCES.with_borrow_mut(|sources| *sources = previous);
    assert!(production.contains(&parent.to_string()), "{production:?}");
    assert!(!production.contains(&child.to_string()), "{production:?}");
}
