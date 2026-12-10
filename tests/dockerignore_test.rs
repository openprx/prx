//! Integration verification for repository `.dockerignore` build-context rules.

use anyhow::ensure;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

const MAX_IGNORE_FILE_BYTES: u64 = 65_536;

#[derive(Clone, Debug)]
struct IgnoreDirective {
    negated: bool,
    rule: String,
}

impl IgnoreDirective {
    fn parse_line(raw: &str) -> Option<Self> {
        let stripped = raw.trim();
        let is_comment_or_blank = stripped.is_empty() || stripped.as_bytes().first() == Some(&b'#');
        if is_comment_or_blank {
            return None;
        }
        let (negated, body) = stripped
            .strip_prefix('!')
            .map_or((false, stripped), |rest| (true, rest));
        let rule = body.trim_end_matches('/').to_owned();
        Some(Self { negated, rule })
    }

    fn applies_to(&self, candidate: &str) -> bool {
        let clean_path = candidate.trim_end_matches('/');
        let exact_hit = clean_path == self.rule;
        let child_hit = clean_path
            .strip_prefix(self.rule.as_str())
            .is_some_and(|rest| rest.starts_with('/'));
        let ext_hit = self.rule.strip_prefix("*.").is_some_and(|ext| {
            let suffix = format!(".{ext}");
            clean_path.ends_with(&suffix)
        });
        let wildcard_hit = self
            .rule
            .split_once('*')
            .is_some_and(|(head, tail)| clean_path.starts_with(head) && clean_path.ends_with(tail));
        exact_hit || child_hit || ext_hit || wildcard_hit
    }
}

fn load_repo_ignore_text() -> anyhow::Result<String> {
    let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let file_path = manifest_root.join(".dockerignore");
    let handle = File::open(&file_path)?;
    let mut buffer = String::new();
    let bytes_read = handle.take(MAX_IGNORE_FILE_BYTES + 1).read_to_string(&mut buffer)?;
    ensure!(
        u64::try_from(bytes_read).unwrap_or(u64::MAX) <= MAX_IGNORE_FILE_BYTES,
        ".dockerignore exceeded bounded read cap"
    );
    Ok(buffer)
}

fn compile_directives(source: &str) -> Vec<IgnoreDirective> {
    source.lines().filter_map(IgnoreDirective::parse_line).collect()
}

fn path_is_filtered(directives: &[IgnoreDirective], candidate: &str) -> bool {
    let mut filtered = false;
    for directive in directives {
        if directive.applies_to(candidate) {
            filtered = !directive.negated;
        }
    }
    filtered
}

#[core::prelude::v1::test]
fn repository_dockerignore_is_present_and_well_formed() -> anyhow::Result<()> {
    let raw_text = load_repo_ignore_text()?;
    let directives = compile_directives(&raw_text);
    ensure!(
        !directives.is_empty(),
        "expected non-empty rule set in repository .dockerignore"
    );

    for (zero_idx, raw_line) in raw_text.lines().enumerate() {
        let line_no = zero_idx + 1;
        let stripped = raw_line.trim();
        if stripped.is_empty() || stripped.as_bytes().first() == Some(&b'#') {
            continue;
        }
        let no_trailing = raw_line.trim_end();
        ensure!(
            no_trailing == no_trailing.trim_start(),
            "directive on line {line_no} carries leading indentation: {raw_line:?}"
        );
        let double_star_hits = stripped.matches("**").count();
        ensure!(
            double_star_hits <= 2,
            "directive on line {line_no} contains excessive recursive wildcards: {stripped}"
        );
    }
    Ok(())
}

#[core::prelude::v1::test]
fn sensitive_and_non_runtime_artifacts_are_filtered_out() -> anyhow::Result<()> {
    let directives = compile_directives(&load_repo_ignore_text()?);
    let blocked_probes = [
        ".git",
        ".git/HEAD",
        ".git/objects/pack/pack-01.idx",
        ".githooks",
        "target",
        "target/debug/prx",
        "target/release/prx",
        "docs",
        "tests",
        "README.md",
        "CHANGELOG.md",
        "architecture.png",
        "runtime.db",
        "runtime.db-journal",
        ".DS_Store",
        ".github",
        ".github/workflows/ci-run.yml",
        "deny.toml",
        "LICENSE",
        ".env",
        ".env.local",
        ".tmp_scratch",
    ];

    for probe in blocked_probes {
        ensure!(
            path_is_filtered(&directives, probe),
            "expected Docker build context to exclude {probe}"
        );
    }
    Ok(())
}

#[core::prelude::v1::test]
fn rust_build_inputs_and_negated_templates_stay_in_context() -> anyhow::Result<()> {
    let directives = compile_directives(&load_repo_ignore_text()?);
    let retained_probes = [
        "Cargo.toml",
        "Cargo.lock",
        "src",
        "src/lib.rs",
        "src/main.rs",
        ".env.example",
    ];

    for probe in retained_probes {
        ensure!(
            !path_is_filtered(&directives, probe),
            "expected Docker build context to retain {probe}"
        );
    }
    Ok(())
}

#[core::prelude::v1::test]
fn directive_evaluator_handles_hierarchy_globs_and_negation() -> anyhow::Result<()> {
    let synthetic = compile_directives(
        "
        # synthetic rule table
        .git
        target/
        *.db
        .env*
        !.env.template
        ",
    );

    ensure!(
        path_is_filtered(&synthetic, ".git/config"),
        "nested child under ignored directory must be filtered"
    );
    ensure!(
        path_is_filtered(&synthetic, "target/ci/prx"),
        "trailing-slash directory rule must filter descendants"
    );
    ensure!(
        path_is_filtered(&synthetic, "session.db"),
        "extension wildcard must filter matching filenames"
    );
    ensure!(
        path_is_filtered(&synthetic, ".env.staging"),
        "prefix wildcard must filter secret env variants"
    );
    ensure!(
        !path_is_filtered(&synthetic, ".env.template"),
        "negation directive must re-admit explicit template file"
    );
    ensure!(
        !path_is_filtered(&synthetic, "src/agent/mod.rs"),
        "unmatched source path must remain included"
    );
    Ok(())
}
