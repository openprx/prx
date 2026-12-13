//! Pure-Rust read-only compiler and test diagnostic parser tool (`build_diagnostics`).
//!
//! Extracts structured, deduplicated diagnostics (`file`, `line`, `col`,
//! `severity`, `code`, `message`) from Cargo JSON, `rustc`, TypeScript (`tsc`),
//! Python/`pytest`, and Go build/test logs without spawning subprocesses.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::security::SecurityPolicy;
use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

const DEFAULT_MAX_ITEMS: usize = 50;
const MIN_MAX_ITEMS: usize = 1;
const HARD_MAX_ITEMS: usize = 200;
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticFormat {
    Auto,
    CargoJson,
    Rustc,
    Tsc,
    Pytest,
    Go,
}

impl DiagnosticFormat {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "cargo_json" => Some(Self::CargoJson),
            "rustc" => Some(Self::Rustc),
            "tsc" => Some(Self::Tsc),
            "pytest" => Some(Self::Pytest),
            "go" => Some(Self::Go),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CargoJson => "cargo_json",
            Self::Rustc => "rustc",
            Self::Tsc => "tsc",
            Self::Pytest => "pytest",
            Self::Go => "go",
        }
    }
}

/// One structured compiler or test diagnostic item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiagnosticItem {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    pub severity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    pub tool: &'static str,
}

/// Pure-Rust read-only parallel-safe compiler/test diagnostic parser tool.
pub struct BuildDiagnosticsTool {
    security: Arc<SecurityPolicy>,
    working_root: Option<PathBuf>,
}

impl BuildDiagnosticsTool {
    #[must_use]
    pub const fn new(security: Arc<SecurityPolicy>) -> Self {
        Self {
            security,
            working_root: None,
        }
    }

    #[must_use]
    pub fn with_workdir(mut self, workdir: Option<PathBuf>) -> Self {
        self.working_root = workdir;
        self
    }

    fn working_root(&self) -> PathBuf {
        crate::security::path_policy::effective_root(self.working_root.as_deref(), &self.security).to_path_buf()
    }
}

/// Strip ANSI CSI escape sequences (`ESC [ ... final_byte`) from compiler logs.
fn strip_ansi_escapes(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn is_rustc_summary_message(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    lower.starts_with("aborting due to ")
        || lower.starts_with("could not compile ")
        || lower.starts_with("for more information about ")
        || lower.starts_with("some errors have detailed explanations")
        || lower.starts_with("build failed, waiting for other jobs")
        || lower.ends_with(" warnings emitted")
        || lower.ends_with(" warning emitted")
        || lower.contains(" generated ") && lower.contains(" warning")
}

/// Parse `path:line:col` or `path:line` from the right so Windows drive paths remain intact.
fn parse_file_line_col(loc: &str) -> Option<(String, u32, Option<u32>)> {
    let trimmed = loc.trim();
    let (left, last) = trimmed.rsplit_once(':')?;
    let last_num = last.trim().parse::<u32>().ok()?;
    if let Some((file_part, mid)) = left.rsplit_once(':')
        && let Ok(line_num) = mid.trim().parse::<u32>()
    {
        let file = file_part.trim();
        if !file.is_empty() {
            return Some((file.to_owned(), line_num, Some(last_num)));
        }
    }
    let file = left.trim();
    if file.is_empty() {
        return None;
    }
    Some((file.to_owned(), last_num, None))
}

fn parse_cargo_json(raw: &str) -> Vec<DiagnosticItem> {
    let mut items = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if value.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg_obj) = value.get("message") else {
            continue;
        };
        let Some(level) = msg_obj.get("level").and_then(Value::as_str) else {
            continue;
        };
        let severity = if level.starts_with("error") {
            "error"
        } else if level == "warning" {
            "warning"
        } else {
            continue;
        };
        let Some(message) = msg_obj.get("message").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if message.is_empty() {
            continue;
        }
        let code = msg_obj
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let spans = msg_obj.get("spans").and_then(Value::as_array);
        let chosen_span = spans.and_then(|arr| {
            arr.iter()
                .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                .or_else(|| arr.first())
        });
        if chosen_span.is_none() && code.is_none() && is_rustc_summary_message(message) {
            continue;
        }
        let file = chosen_span
            .and_then(|s| s.get("file_name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let line = chosen_span
            .and_then(|s| s.get("line_start"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        let col = chosen_span
            .and_then(|s| s.get("column_start"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok());
        items.push(DiagnosticItem {
            file,
            line,
            col,
            severity: severity.to_owned(),
            code,
            message: message.to_owned(),
            tool: "cargo_json",
        });
    }
    items
}

fn parse_rustc_header(line: &str) -> Option<(&'static str, Option<String>, String)> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("error[")
        && let Some((code, msg)) = rest.split_once("]: ")
    {
        return Some(("error", Some(code.trim().to_owned()), msg.trim().to_owned()));
    }
    if let Some(msg) = trimmed.strip_prefix("error: ") {
        return Some(("error", None, msg.trim().to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("warning[")
        && let Some((code, msg)) = rest.split_once("]: ")
    {
        return Some(("warning", Some(code.trim().to_owned()), msg.trim().to_owned()));
    }
    if let Some(msg) = trimmed.strip_prefix("warning: ") {
        return Some(("warning", None, msg.trim().to_owned()));
    }
    None
}

fn parse_rustc_text(cleaned: &str) -> Vec<DiagnosticItem> {
    let mut items = Vec::new();
    let mut pending: Option<(&'static str, Option<String>, String)> = None;

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if let Some(header) = parse_rustc_header(trimmed) {
            if let Some((sev, code, msg)) = pending.take()
                && (code.is_some() || !is_rustc_summary_message(&msg))
            {
                items.push(DiagnosticItem {
                    file: String::new(),
                    line: None,
                    col: None,
                    severity: sev.to_owned(),
                    code,
                    message: msg,
                    tool: "rustc",
                });
            }
            if header.1.is_some() || !is_rustc_summary_message(&header.2) {
                pending = Some(header);
            }
            continue;
        }
        if let Some(loc) = trimmed.strip_prefix("--> ")
            && let Some((sev, code, msg)) = pending.take()
        {
            let (file, line_no, col_no) = parse_file_line_col(loc).unwrap_or_else(|| (loc.trim().to_owned(), 0, None));
            items.push(DiagnosticItem {
                file,
                line: (line_no > 0).then_some(line_no),
                col: col_no,
                severity: sev.to_owned(),
                code,
                message: msg,
                tool: "rustc",
            });
        }
    }

    if let Some((sev, code, msg)) = pending
        && (code.is_some() || !is_rustc_summary_message(&msg))
    {
        items.push(DiagnosticItem {
            file: String::new(),
            line: None,
            col: None,
            severity: sev.to_owned(),
            code,
            message: msg,
            tool: "rustc",
        });
    }

    items
}

fn split_ts_code_message(rest: &str) -> (Option<String>, String) {
    let trimmed = rest.trim();
    if let Some((code, msg)) = trimmed.split_once(": ") {
        let code_trimmed = code.trim();
        if code_trimmed
            .strip_prefix("TS")
            .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
        {
            return (Some(code_trimmed.to_owned()), msg.trim().to_owned());
        }
    }
    (None, trimmed.to_owned())
}

fn parse_tsc(cleaned: &str) -> Vec<DiagnosticItem> {
    let mut items = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim();
        // Format 1: path(line,col): error TS1234: msg
        for (marker, severity) in [("): error ", "error"), ("): warning ", "warning")] {
            if let Some((left, right)) = trimmed.split_once(marker)
                && let Some((file, coords)) = left.rsplit_once('(')
                && let Some((line_s, col_s)) = coords.split_once(',')
                && let (Ok(line_no), Ok(col_no)) = (line_s.trim().parse::<u32>(), col_s.trim().parse::<u32>())
            {
                let file = file.trim();
                if !file.is_empty() {
                    let (code, message) = split_ts_code_message(right);
                    items.push(DiagnosticItem {
                        file: file.to_owned(),
                        line: Some(line_no),
                        col: Some(col_no),
                        severity: severity.to_owned(),
                        code,
                        message,
                        tool: "tsc",
                    });
                }
                break;
            }
        }
        // Format 2: path:line:col - error TS1234: msg
        for (marker, severity) in [(" - error ", "error"), (" - warning ", "warning")] {
            if let Some((left, right)) = trimmed.split_once(marker)
                && let Some((file, line_no, Some(col_no))) = parse_file_line_col(left)
            {
                let (code, message) = split_ts_code_message(right);
                items.push(DiagnosticItem {
                    file,
                    line: Some(line_no),
                    col: Some(col_no),
                    severity: severity.to_owned(),
                    code,
                    message,
                    tool: "tsc",
                });
                break;
            }
        }
    }
    items
}

fn is_python_exception_line(trimmed: &str) -> bool {
    let candidate = trimmed
        .strip_prefix("E   ")
        .or_else(|| trimmed.strip_prefix("E\t"))
        .unwrap_or(trimmed)
        .trim();
    if candidate.is_empty() {
        return false;
    }
    let head = candidate.split_once(':').map_or(candidate, |(name, _)| name).trim();
    if head.is_empty() || head.contains(' ') {
        return false;
    }
    head.ends_with("Error")
        || head.ends_with("Exception")
        || head == "KeyboardInterrupt"
        || head == "SystemExit"
        || head == "StopIteration"
}

fn normalize_pytest_file(path: &str) -> &str {
    let trimmed = path.trim();
    trimmed.strip_prefix("./").unwrap_or(trimmed)
}

fn python_exception_type(msg: &str) -> Option<&str> {
    let trimmed = msg.trim();
    let head = trimmed.split_once(':').map_or(trimmed, |(name, _)| name).trim();
    if !head.is_empty() && !head.contains(' ') && is_python_exception_line(head) {
        Some(head)
    } else {
        None
    }
}

fn pytest_func_matches_test_name(func_name: &str, test_name: &str) -> bool {
    let norm_func = func_name.trim().replace('.', "::");
    let norm_test = test_name.trim().replace('.', "::");
    if norm_func == norm_test {
        return true;
    }
    let func_leaf = norm_func.rsplit("::").next().unwrap_or(&norm_func);
    let test_leaf = norm_test.rsplit("::").next().unwrap_or(&norm_test);
    if func_leaf == test_leaf {
        return true;
    }
    // If both carry explicit parameter suffixes (e.g. `test_add[1]` vs `test_add[2]`),
    // they denote distinct parametrized cases and must not merge.
    if func_leaf.contains('[') && test_leaf.contains('[') {
        return false;
    }
    let func_base = func_leaf.split('[').next().unwrap_or(func_leaf);
    let test_base = test_leaf.split('[').next().unwrap_or(test_leaf);
    func_base == test_base
}

fn parse_pytest_section_header(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with("___") || !trimmed.ends_with("___") {
        return None;
    }
    let inner = trimmed.trim_matches('_').trim();
    if inner.is_empty() || inner.chars().all(|c| c == '=' || c == '-') {
        return None;
    }
    Some(inner.to_owned())
}

fn pytest_detail_matches(tb_msg: &str, summary_detail: &str) -> bool {
    let tb = tb_msg.trim();
    let sum = summary_detail.trim();
    if tb == sum || tb.starts_with(sum) || sum.starts_with(tb) {
        return true;
    }
    if let Some((_, tb_body)) = tb.split_once(": ") {
        let tb_body = tb_body.trim();
        if !tb_body.is_empty() && (tb_body == sum || tb_body.starts_with(sum) || sum.starts_with(tb_body)) {
            return true;
        }
    }
    if tb == "AssertionError" && sum.starts_with("assert ") {
        return true;
    }
    match (python_exception_type(tb), python_exception_type(sum)) {
        (Some(tb_ty), Some(sum_ty)) => tb_ty == sum_ty,
        _ => false,
    }
}

fn merge_pytest_summary_message(tb_msg: &str, test_name: Option<&str>, summary_detail: Option<&str>) -> String {
    let best_detail = match summary_detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(detail) if detail.len() > tb_msg.trim().len() => detail,
        _ => tb_msg.trim(),
    };
    test_name.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
        || best_detail.to_owned(),
        |test| {
            let prefix = format!("{test}: ");
            if best_detail.starts_with(&prefix) {
                best_detail.to_owned()
            } else {
                format!("{test}: {best_detail}")
            }
        },
    )
}

struct PytestEntry {
    item: DiagnosticItem,
    is_summary: bool,
    test_name: Option<String>,
    detail: Option<String>,
    func_name: Option<String>,
    merged: bool,
}

fn parse_pytest(cleaned: &str) -> Vec<DiagnosticItem> {
    let mut entries: Vec<PytestEntry> = Vec::new();
    let mut pending_frame: Option<(String, u32, Option<String>)> = None;
    let mut current_section_test: Option<String> = None;
    let mut pending_e_detail: Option<String> = None;

    for line in cleaned.lines() {
        let trimmed = line.trim();

        if trimmed.starts_with("===") && trimmed.ends_with("===") {
            current_section_test = None;
            pending_e_detail = None;
            continue;
        }
        if let Some(section_test) = parse_pytest_section_header(trimmed) {
            current_section_test = Some(section_test);
            pending_e_detail = None;
            continue;
        }

        // 1. Short summary lines: `FAILED path::test - msg` or `ERROR path::test - msg`
        if let Some(rest) = trimmed
            .strip_prefix("FAILED ")
            .or_else(|| trimmed.strip_prefix("ERROR "))
        {
            let (node_id, detail) = rest
                .split_once(" - ")
                .map_or_else(|| (rest.trim(), None), |(n, m)| (n.trim(), Some(m.trim())));
            let (file, test_name) = node_id
                .split_once("::")
                .map_or((node_id, None), |(f, t)| (f.trim(), Some(t.trim())));
            if !file.is_empty() && (test_name.is_some() || file.ends_with(".py")) {
                let detail_non_empty = detail.filter(|m| !m.is_empty());
                let message = match (test_name, detail_non_empty) {
                    (Some(t), Some(m)) => format!("{t}: {m}"),
                    (Some(t), None) => format!("test failed: {t}"),
                    (None, Some(m)) => m.to_owned(),
                    (None, None) => "test failed".to_owned(),
                };
                entries.push(PytestEntry {
                    item: DiagnosticItem {
                        file: file.to_owned(),
                        line: None,
                        col: None,
                        severity: "error".to_owned(),
                        code: None,
                        message,
                        tool: "pytest",
                    },
                    is_summary: true,
                    test_name: test_name.map(str::to_owned),
                    detail: detail_non_empty.map(str::to_owned),
                    func_name: None,
                    merged: false,
                });
            }
            continue;
        }

        // Track pytest `E   <detail>` lines (e.g. `E       assert 3 == 4`) so bare
        // `path.py:line: AssertionError` frames carry the assertion expression.
        if let Some(e_rest) = trimmed.strip_prefix("E   ").or_else(|| trimmed.strip_prefix("E\t")) {
            let detail = e_rest.trim();
            if !detail.is_empty() && pending_e_detail.is_none() {
                pending_e_detail = Some(detail.to_owned());
            }
        }

        // 2. Python traceback frame: `File "path", line N[, in func]`
        if let Some(after_file) = trimmed.strip_prefix("File \"")
            && let Some((file_path, after_quote)) = after_file.split_once("\", line ")
        {
            let digits: String = after_quote.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(line_no) = digits.parse::<u32>() {
                let func = after_quote
                    .split_once(", in ")
                    .map(|(_, f)| f.trim().to_owned())
                    .filter(|f| !f.is_empty())
                    .or_else(|| current_section_test.clone());
                pending_frame = Some((file_path.to_owned(), line_no, func));
                continue;
            }
        }

        // Attach exception message to innermost traceback frame.
        if pending_frame.is_some() && is_python_exception_line(trimmed) {
            if let Some((file, line_no, func)) = pending_frame.take() {
                let msg = trimmed
                    .strip_prefix("E   ")
                    .or_else(|| trimmed.strip_prefix("E\t"))
                    .unwrap_or(trimmed)
                    .trim();
                pending_e_detail = None;
                entries.push(PytestEntry {
                    item: DiagnosticItem {
                        file,
                        line: Some(line_no),
                        col: None,
                        severity: "error".to_owned(),
                        code: None,
                        message: msg.to_owned(),
                        tool: "pytest",
                    },
                    is_summary: false,
                    test_name: None,
                    detail: None,
                    func_name: func,
                    merged: false,
                });
            }
            continue;
        }

        // 3. Pytest `--tb=short` / `--tb=long` inline frame: `path.py:line: ExceptionName[: msg]`
        if let Some(py_idx) = trimmed.find(".py:") {
            let file_end = py_idx.saturating_add(3);
            if let Some(file_part) = trimmed.get(..file_end)
                && !file_part.contains(' ')
                && let Some(after_colon) = trimmed.get(file_end.saturating_add(1)..)
                && let Some((line_s, rest)) = after_colon.split_once(": ")
                && let Ok(line_no) = line_s.trim().parse::<u32>()
            {
                let rest_trimmed = rest.trim();
                if is_python_exception_line(rest_trimmed) {
                    let e_detail = pending_e_detail.take();
                    let message = match e_detail.as_deref() {
                        Some(detail) if !rest_trimmed.contains(':') && !detail.starts_with(rest_trimmed) => {
                            format!("{rest_trimmed}: {detail}")
                        }
                        _ => rest_trimmed.to_owned(),
                    };
                    entries.push(PytestEntry {
                        item: DiagnosticItem {
                            file: file_part.to_owned(),
                            line: Some(line_no),
                            col: None,
                            severity: "error".to_owned(),
                            code: None,
                            message,
                            tool: "pytest",
                        },
                        is_summary: false,
                        test_name: None,
                        detail: e_detail,
                        func_name: current_section_test.clone(),
                        merged: false,
                    });
                }
            }
        }
    }

    if let Some((file, line_no, func)) = pending_frame {
        let message = func
            .as_deref()
            .map_or_else(|| "traceback frame".to_owned(), |f| format!("traceback in {f}"));
        entries.push(PytestEntry {
            item: DiagnosticItem {
                file,
                line: Some(line_no),
                col: None,
                severity: "error".to_owned(),
                code: None,
                message,
                tool: "pytest",
            },
            is_summary: false,
            test_name: None,
            detail: None,
            func_name: func,
            merged: false,
        });
    }

    // Merge pytest summary lines into matching same-file traceback entries so
    // a single failure is not double-counted while preserving line + test name.
    // Deduplicate identical summary lines first so repeated `FAILED` lines in
    // `-ra` output do not survive as unmerged line-less duplicates.
    let mut seen_summaries: HashSet<(String, Option<String>, Option<String>)> = HashSet::new();
    let entry_count = entries.len();
    for idx in 0..entry_count {
        let Some(is_summary) = entries.get(idx).map(|e| e.is_summary) else {
            continue;
        };
        if !is_summary {
            continue;
        }
        let Some((sum_file, sum_test_name, sum_detail)) = entries
            .get(idx)
            .map(|e| (e.item.file.clone(), e.test_name.clone(), e.detail.clone()))
        else {
            continue;
        };
        let norm_sum_file = normalize_pytest_file(&sum_file);
        let summary_key = (norm_sum_file.to_owned(), sum_test_name.clone(), sum_detail.clone());
        if !seen_summaries.insert(summary_key) {
            if let Some(sum_entry) = entries.get_mut(idx) {
                sum_entry.merged = true;
            }
            continue;
        }

        let mut target_idx = entries.iter().position(|e| {
            !e.is_summary
                && !e.merged
                && e.item.line.is_some()
                && normalize_pytest_file(&e.item.file) == norm_sum_file
                && e.func_name
                    .as_deref()
                    .zip(sum_test_name.as_deref())
                    .is_some_and(|(func, test)| pytest_func_matches_test_name(func, test))
                && sum_detail
                    .as_deref()
                    .is_none_or(|detail| pytest_detail_matches(&e.item.message, detail))
        });

        if target_idx.is_none()
            && let Some(detail) = sum_detail.as_deref()
        {
            target_idx = entries.iter().position(|e| {
                !e.is_summary
                    && !e.merged
                    && e.item.line.is_some()
                    && normalize_pytest_file(&e.item.file) == norm_sum_file
                    && pytest_detail_matches(&e.item.message, detail)
            });
        }

        if target_idx.is_none() && sum_detail.is_none() {
            target_idx = entries.iter().position(|e| {
                !e.is_summary
                    && !e.merged
                    && e.item.line.is_some()
                    && normalize_pytest_file(&e.item.file) == norm_sum_file
            });
        }

        if let Some(tb_idx) = target_idx {
            if let Some(tb_entry) = entries.get_mut(tb_idx) {
                tb_entry.item.message = merge_pytest_summary_message(
                    &tb_entry.item.message,
                    sum_test_name.as_deref(),
                    sum_detail.as_deref(),
                );
                tb_entry.merged = true;
            }
            if let Some(sum_entry) = entries.get_mut(idx) {
                sum_entry.merged = true;
            }
        }
    }

    entries
        .into_iter()
        .filter(|e| !(e.is_summary && e.merged))
        .map(|e| e.item)
        .collect()
}

fn parse_go(cleaned: &str) -> Vec<DiagnosticItem> {
    let mut items = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("--- FAIL: ") {
            let detail = rest.trim();
            if !detail.is_empty() {
                items.push(DiagnosticItem {
                    file: String::new(),
                    line: None,
                    col: None,
                    severity: "error".to_owned(),
                    code: Some("FAIL".to_owned()),
                    message: detail.to_owned(),
                    tool: "go",
                });
            }
            continue;
        }

        // Go compiler / vet / test diagnostic: `[vet: ]path.go:line:col: msg` or `[vet: ]path.go:line: msg`
        let candidate = trimmed
            .strip_prefix("vet:")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map_or(trimmed, str::trim_start);
        if let Some(go_idx) = candidate.find(".go:") {
            let file_end = go_idx.saturating_add(3);
            let Some(file_part) = candidate.get(..file_end) else {
                continue;
            };
            if file_part.is_empty() || file_part.contains(' ') {
                continue;
            }
            let Some(after_go) = candidate.get(file_end.saturating_add(1)..) else {
                continue;
            };
            if let Some((line_s, rest)) = after_go.split_once(':')
                && let Ok(line_no) = line_s.trim().parse::<u32>()
            {
                let (col_no, msg) = if let Some((col_s, after_col)) = rest.split_once(':')
                    && let Ok(col) = col_s.trim().parse::<u32>()
                {
                    (Some(col), after_col.trim())
                } else {
                    (None, rest.trim())
                };
                if !msg.is_empty() {
                    items.push(DiagnosticItem {
                        file: file_part.to_owned(),
                        line: Some(line_no),
                        col: col_no,
                        severity: "error".to_owned(),
                        code: None,
                        message: msg.to_owned(),
                        tool: "go",
                    });
                }
            }
        }
    }
    items
}

fn parse_diagnostics(raw: &str, format: DiagnosticFormat) -> (Vec<DiagnosticItem>, &'static str) {
    match format {
        DiagnosticFormat::CargoJson => (parse_cargo_json(raw), "cargo_json"),
        DiagnosticFormat::Rustc => {
            let cleaned = strip_ansi_escapes(raw);
            (parse_rustc_text(&cleaned), "rustc")
        }
        DiagnosticFormat::Tsc => {
            let cleaned = strip_ansi_escapes(raw);
            (parse_tsc(&cleaned), "tsc")
        }
        DiagnosticFormat::Pytest => {
            let cleaned = strip_ansi_escapes(raw);
            (parse_pytest(&cleaned), "pytest")
        }
        DiagnosticFormat::Go => {
            let cleaned = strip_ansi_escapes(raw);
            (parse_go(&cleaned), "go")
        }
        DiagnosticFormat::Auto => {
            let cargo_items = parse_cargo_json(raw);
            if !cargo_items.is_empty() {
                return (cargo_items, "cargo_json");
            }
            let cleaned = strip_ansi_escapes(raw);
            let mut combined = Vec::new();
            combined.extend(parse_rustc_text(&cleaned));
            combined.extend(parse_tsc(&cleaned));
            combined.extend(parse_pytest(&cleaned));
            combined.extend(parse_go(&cleaned));
            (combined, "auto")
        }
    }
}

fn deduplicate_preserving_order(items: Vec<DiagnosticItem>) -> Vec<DiagnosticItem> {
    let mut seen: HashSet<(String, Option<u32>, Option<u32>, Option<String>, String)> =
        HashSet::with_capacity(items.len());
    let mut unique = Vec::with_capacity(items.len());
    for item in items {
        let key = (
            item.file.clone(),
            item.line,
            item.col,
            item.code.clone(),
            item.message.clone(),
        );
        if seen.insert(key) {
            unique.push(item);
        }
    }
    unique
}

#[async_trait]
impl Tool for BuildDiagnosticsTool {
    fn name(&self) -> &str {
        "build_diagnostics"
    }

    fn description(&self) -> &str {
        "Parse compiler and test output (Cargo JSON, rustc, TypeScript tsc, Python/pytest, Go) into deduplicated structured diagnostics with file, line, column, severity, code, and message. Read-only and parallel-safe."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Raw compiler or test output text to parse directly"
                },
                "path": {
                    "type": "string",
                    "description": "Relative file path inside the workspace to read a build or test log (reads trailing 2 MiB window for larger files) when 'text' is omitted"
                },
                "format": {
                    "type": "string",
                    "enum": ["auto", "cargo_json", "rustc", "tsc", "pytest", "go"],
                    "description": "Diagnostic format parser to apply (default: 'auto')"
                },
                "max_items": {
                    "type": "integer",
                    "description": "Maximum number of diagnostics to return (default: 50, range: 1..=200)"
                },
                "include_warnings": {
                    "type": "boolean",
                    "description": "Include warnings in the returned diagnostics list (default: false)"
                }
            }
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::FileSystem]
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let format_raw = args.get("format").and_then(Value::as_str).unwrap_or("auto");
        let Some(format) = DiagnosticFormat::parse(format_raw) else {
            return Ok(ToolResult::failed(format!(
                "Unsupported format '{format_raw}'; expected one of: auto, cargo_json, rustc, tsc, pytest, go"
            )));
        };
        let max_items = args
            .get("max_items")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DEFAULT_MAX_ITEMS, |n| n.clamp(MIN_MAX_ITEMS, HARD_MAX_ITEMS));
        let include_warnings = args.get("include_warnings").and_then(Value::as_bool).unwrap_or(false);

        let (raw_input, input_truncated, input_bytes_total, input_bytes_read, input_window) =
            if let Some(text) = args.get("text").and_then(Value::as_str) {
                let len = text.len();
                (
                    text.to_owned(),
                    false,
                    u64::try_from(len).unwrap_or(u64::MAX),
                    len,
                    "full",
                )
            } else if let Some(rel_path) = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !self.security.is_path_allowed(rel_path) {
                    return Ok(ToolResult::failed(format!(
                        "Path not allowed by security policy: {rel_path}"
                    )));
                }
                let root = self.working_root();
                let candidate = Path::new(rel_path);
                let target = if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    root.join(candidate)
                };
                let resolved = match tokio::fs::canonicalize(&target).await {
                    Ok(p) => p,
                    Err(err) => {
                        return Ok(ToolResult::failed(format!(
                            "Failed to resolve path '{rel_path}': {err}"
                        )));
                    }
                };
                if !self.security.is_resolved_path_allowed(&resolved) {
                    return Ok(ToolResult::failed(format!(
                        "Resolved path not allowed by security policy: {}",
                        resolved.display()
                    )));
                }
                let meta = match tokio::fs::metadata(&resolved).await {
                    Ok(m) => m,
                    Err(err) => {
                        return Ok(ToolResult::failed(format!(
                            "Failed to inspect path '{rel_path}': {err}"
                        )));
                    }
                };
                if !meta.is_file() {
                    return Ok(ToolResult::failed(format!("Path is not a regular file: {rel_path}")));
                }
                let total_bytes = meta.len();
                let mut file = match tokio::fs::File::open(&resolved).await {
                    Ok(f) => f,
                    Err(err) => {
                        return Ok(ToolResult::failed(format!("Failed to open '{rel_path}': {err}")));
                    }
                };
                if total_bytes > MAX_LOG_BYTES {
                    let seek_offset = total_bytes.saturating_sub(MAX_LOG_BYTES);
                    if let Err(err) = file.seek(SeekFrom::Start(seek_offset)).await {
                        return Ok(ToolResult::failed(format!("Failed to seek '{rel_path}': {err}")));
                    }
                    let mut buf = Vec::new();
                    if let Err(err) = file.take(MAX_LOG_BYTES).read_to_end(&mut buf).await {
                        return Ok(ToolResult::failed(format!("Failed to read '{rel_path}': {err}")));
                    }
                    let tail_bytes = buf.iter().position(|&b| b == b'\n').map_or_else(
                        || {
                            let utf8_start = buf.iter().position(|&b| (b & 0xC0) != 0x80).unwrap_or(buf.len());
                            buf.get(utf8_start..).unwrap_or(&[])
                        },
                        |nl_pos| buf.get(nl_pos.saturating_add(1)..).unwrap_or(&[]),
                    );
                    let text = String::from_utf8_lossy(tail_bytes).into_owned();
                    (text, true, total_bytes, tail_bytes.len(), "tail")
                } else {
                    let mut buf = Vec::new();
                    if let Err(err) = file.take(MAX_LOG_BYTES).read_to_end(&mut buf).await {
                        return Ok(ToolResult::failed(format!("Failed to read '{rel_path}': {err}")));
                    }
                    let bytes_read = buf.len();
                    let bytes_total = total_bytes.max(u64::try_from(bytes_read).unwrap_or(u64::MAX));
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    (text, false, bytes_total, bytes_read, "full")
                }
            } else {
                return Ok(ToolResult::failed("Either 'text' or 'path' parameter is required"));
            };

        let (parsed, detected_format) = parse_diagnostics(&raw_input, format);
        let deduped = deduplicate_preserving_order(parsed);
        let error_count = deduped.iter().filter(|d| d.severity == "error").count();
        let warning_count = deduped.iter().filter(|d| d.severity == "warning").count();

        let mut filtered: Vec<DiagnosticItem> = deduped
            .into_iter()
            .filter(|d| include_warnings || d.severity == "error")
            .collect();
        let truncated = filtered.len() > max_items;
        filtered.truncate(max_items);

        let summary = if filtered.is_empty() {
            if warning_count > 0 && !include_warnings {
                format!("0 error(s), {warning_count} warning(s) (warnings hidden; set include_warnings=true to show)")
            } else {
                format!("0 error(s), 0 warning(s) detected (format={detected_format})")
            }
        } else if truncated {
            format!(
                "{error_count} error(s), {warning_count} warning(s) (showing first {} of diagnostics; format={detected_format})",
                filtered.len()
            )
        } else {
            format!(
                "{error_count} error(s), {warning_count} warning(s) (showing {} diagnostic(s); format={detected_format})",
                filtered.len()
            )
        };

        let payload = json!({
            "summary": summary,
            "requested_format": format.as_str(),
            "detected_format": detected_format,
            "errors": error_count,
            "warnings": warning_count,
            "truncated": truncated,
            "input_truncated": input_truncated,
            "input_bytes_total": input_bytes_total,
            "input_bytes_read": input_bytes_read,
            "input_window": input_window,
            "diagnostics": filtered,
        });

        let output = serde_json::to_string_pretty(&payload)?;
        Ok(ToolResult::succeeded(output))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::security::AutonomyLevel;

    fn make_tool(ws: &Path) -> BuildDiagnosticsTool {
        let security = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: ws.to_path_buf(),
            ..SecurityPolicy::default()
        });
        BuildDiagnosticsTool::new(security)
    }

    #[tokio::test]
    async fn parses_cargo_json_and_filters_warnings_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());
        let log = concat!(
            r#"{"reason":"compiler-message","message":{"level":"error","message":"mismatched types","code":{"code":"E0308"},"spans":[{"file_name":"src/lib.rs","line_start":12,"column_start":5,"is_primary":true}]}}"#,
            "\n",
            r#"{"reason":"compiler-message","message":{"level":"warning","message":"unused variable: `x`","code":{"code":"unused_variables"},"spans":[{"file_name":"src/lib.rs","line_start":3,"column_start":9,"is_primary":true}]}}"#,
            "\n",
            r#"{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[]}}"#,
            "\n"
        );

        let res = tool.execute(json!({"text": log})).await.expect("execute");
        assert!(res.success);
        let parsed: Value = serde_json::from_str(&res.output).expect("valid json");
        assert_eq!(parsed["errors"], 1);
        assert_eq!(parsed["warnings"], 1);
        assert_eq!(parsed["detected_format"], "cargo_json");
        let diags = parsed["diagnostics"].as_array().expect("diagnostics array");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["file"], "src/lib.rs");
        assert_eq!(diags[0]["line"], 12);
        assert_eq!(diags[0]["col"], 5);
        assert_eq!(diags[0]["code"], "E0308");

        let with_warn = tool
            .execute(json!({"text": log, "include_warnings": true}))
            .await
            .expect("execute with warnings");
        let parsed_warn: Value = serde_json::from_str(&with_warn.output).expect("valid json");
        assert_eq!(parsed_warn["diagnostics"].as_array().expect("array").len(), 2);
    }

    #[tokio::test]
    async fn parses_rustc_text_with_ansi_and_deduplicates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());
        let log = "\x1b[1;31merror[E0425]\x1b[0m: cannot find value `foo` in this scope\n  --> src/main.rs:42:9\n\nerror[E0425]: cannot find value `foo` in this scope\n  --> src/main.rs:42:9\n\nwarning: unused import\n  --> src/main.rs:1:5\n";

        let res = tool
            .execute(json!({"text": log, "format": "rustc", "include_warnings": true}))
            .await
            .expect("execute");
        assert!(res.success);
        let parsed: Value = serde_json::from_str(&res.output).expect("json");
        assert_eq!(parsed["errors"], 1);
        assert_eq!(parsed["warnings"], 1);
        let diags = parsed["diagnostics"].as_array().expect("array");
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0]["file"], "src/main.rs");
        assert_eq!(diags[0]["line"], 42);
        assert_eq!(diags[0]["col"], 9);
        assert_eq!(diags[0]["code"], "E0425");
    }

    #[tokio::test]
    async fn parses_typescript_pytest_and_go_diagnostics() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());
        let log = "\
src/app.tsx(14,7): error TS2322: Type 'string' is not assignable to type 'number'.
src/util.ts:28:3 - error TS2345: Argument of type 'null' is not assignable.
FAILED tests/test_math.py::test_div - ZeroDivisionError: division by zero
  File \"src/calc.py\", line 19, in divide
    return a / b
ZeroDivisionError: division by zero
pkg/server.go:88:2: undefined: missingFn
--- FAIL: TestHandler (0.01s)
";

        let res = tool.execute(json!({"text": log})).await.expect("execute");
        assert!(res.success);
        let parsed: Value = serde_json::from_str(&res.output).expect("json");
        assert_eq!(parsed["errors"], 6);
        let diags = parsed["diagnostics"].as_array().expect("array");
        assert_eq!(diags[0]["tool"], "tsc");
        assert_eq!(diags[0]["code"], "TS2322");
        assert_eq!(diags[1]["tool"], "tsc");
        assert_eq!(diags[1]["line"], 28);
        assert_eq!(diags[2]["tool"], "pytest");
        assert_eq!(diags[2]["file"], "tests/test_math.py");
        assert_eq!(diags[3]["tool"], "pytest");
        assert_eq!(diags[3]["file"], "src/calc.py");
        assert_eq!(diags[3]["line"], 19);
        assert_eq!(diags[4]["tool"], "go");
        assert_eq!(diags[4]["file"], "pkg/server.go");
        assert_eq!(diags[4]["line"], 88);
        assert_eq!(diags[4]["col"], 2);
        assert_eq!(diags[5]["tool"], "go");
        assert_eq!(diags[5]["code"], "FAIL");
    }

    #[tokio::test]
    async fn reads_log_file_from_workspace_and_respects_max_items() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("build.log");
        std::fs::write(&log_path, "a.go:1:1: err one\na.go:2:1: err two\na.go:3:1: err three\n").expect("write log");

        let tool = make_tool(dir.path());
        let res = tool
            .execute(json!({"path": "build.log", "format": "go", "max_items": 2}))
            .await
            .expect("execute");
        assert!(res.success, "{:?}", res.error);
        let parsed: Value = serde_json::from_str(&res.output).expect("json");
        assert_eq!(parsed["errors"], 3);
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["input_truncated"], false);
        assert_eq!(parsed["input_window"], "full");
        assert_eq!(parsed["diagnostics"].as_array().expect("array").len(), 2);
    }

    #[tokio::test]
    async fn reads_trailing_window_of_oversized_log_file_and_reports_input_truncation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("huge_build.log");
        let filler_line = "   Compiling prx-crate v0.1.0 (🦀 verbose log padding line)\n";
        let repeat_count = (2_200_000 / filler_line.len()) + 1;
        let mut content = String::with_capacity(repeat_count * filler_line.len() + 256);
        for _ in 0..repeat_count {
            content.push_str(filler_line);
        }
        content.push_str("error[E0308]: mismatched types at tail\n  --> src/tail_err.rs:77:12\n");
        std::fs::write(&log_path, &content).expect("write huge log");

        let tool = make_tool(dir.path());
        let res = tool
            .execute(json!({"path": "huge_build.log", "format": "rustc"}))
            .await
            .expect("execute");
        assert!(res.success, "{:?}", res.error);

        let parsed: Value = serde_json::from_str(&res.output).expect("json");
        assert_eq!(parsed["input_truncated"], true);
        assert_eq!(parsed["input_window"], "tail");
        assert!(
            parsed["input_bytes_total"].as_u64().expect("total u64") > 2_097_152,
            "expected input_bytes_total > 2 MiB, got {}",
            parsed["input_bytes_total"]
        );
        let bytes_read = parsed["input_bytes_read"].as_u64().expect("read u64");
        assert!(bytes_read > 0 && bytes_read <= 2_097_152);
        assert_eq!(parsed["truncated"], false);
        assert_eq!(parsed["errors"], 1);
        let diags = parsed["diagnostics"].as_array().expect("diagnostics array");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["file"], "src/tail_err.rs");
        assert_eq!(diags[0]["line"], 77);
        assert_eq!(diags[0]["col"], 12);
        assert_eq!(diags[0]["code"], "E0308");
    }

    #[tokio::test]
    async fn parses_go_vet_prefixed_diagnostics_under_go_and_auto() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());
        let log = "vet: ./pkg/foo.go:12:5: unreachable code\n";

        for fmt in ["go", "auto"] {
            let res = tool
                .execute(json!({"text": log, "format": fmt}))
                .await
                .expect("execute");
            assert!(res.success, "{:?}", res.error);
            let parsed: Value = serde_json::from_str(&res.output).expect("json");
            assert_eq!(parsed["errors"], 1, "format={fmt}");
            let diags = parsed["diagnostics"].as_array().expect("diagnostics array");
            assert_eq!(diags.len(), 1, "format={fmt}");
            assert_eq!(diags[0]["tool"], "go");
            assert_eq!(diags[0]["file"], "./pkg/foo.go");
            assert_eq!(diags[0]["line"], 12);
            assert_eq!(diags[0]["col"], 5);
            assert_eq!(diags[0]["message"], "unreachable code");
        }
    }

    #[tokio::test]
    async fn deduplicates_pytest_traceback_and_summary_for_same_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());
        let log = "\
=================================== FAILURES ===================================
__________________________________ test_calc ___________________________________
tests/test_app.py:42: AssertionError: assert 2 + 2 == 5
=========================== short test summary info ============================
FAILED tests/test_app.py::test_calc - AssertionError: assert 2 + 2 == 5
";

        let res = tool
            .execute(json!({"text": log, "format": "pytest"}))
            .await
            .expect("execute");
        assert!(res.success, "{:?}", res.error);
        let parsed: Value = serde_json::from_str(&res.output).expect("json");
        assert_eq!(parsed["errors"], 1, "expected merged single error: {parsed}");
        let diags = parsed["diagnostics"].as_array().expect("diagnostics array");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["file"], "tests/test_app.py");
        assert_eq!(diags[0]["line"], 42);
        let msg = diags[0]["message"].as_str().expect("message str");
        assert!(msg.contains("test_calc"), "expected test name in message: {msg}");
        assert!(msg.contains("AssertionError"), "expected error in message: {msg}");

        // Also verify standard File "..." traceback + short-detail summary merges cleanly.
        let native_tb_log = "\
  File \"tests/test_app.py\", line 42, in test_calc
    assert add(2, 2) == 5
E   AssertionError: assert 4 == 5
FAILED tests/test_app.py::test_calc - AssertionError
";
        let res2 = tool
            .execute(json!({"text": native_tb_log, "format": "auto"}))
            .await
            .expect("execute native tb");
        assert!(res2.success, "{:?}", res2.error);
        let parsed2: Value = serde_json::from_str(&res2.output).expect("json");
        assert_eq!(parsed2["errors"], 1, "expected merged single error: {parsed2}");
        let diags2 = parsed2["diagnostics"].as_array().expect("diagnostics array");
        assert_eq!(diags2[0]["file"], "tests/test_app.py");
        assert_eq!(diags2[0]["line"], 42);
        let msg2 = diags2[0]["message"].as_str().expect("message str");
        assert!(msg2.contains("test_calc"), "expected test name: {msg2}");
        assert!(msg2.contains("assert 4 == 5"), "expected rich detail preserved: {msg2}");
    }

    #[tokio::test]
    async fn deduplicates_pytest_bare_assert_and_keeps_parametrized_cases_separate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = make_tool(dir.path());

        // Exact R20 bare-assert fixture with duplicate `-ra` summary line.
        let bare_assert_log = "\
============================= test session starts ==============================
platform darwin -- Python 3.12.0, pytest-8.0.0
collected 3 items

tests/test_math.py F..                                                   [100%]

=================================== FAILURES ===================================
__________________________________ test_add ____________________________________

    def test_add():
>       assert add(1, 2) == 4
E       assert 3 == 4

tests/test_math.py:10: AssertionError
=========================== short test summary info ============================
FAILED tests/test_math.py::test_add - assert 3 == 4
FAILED tests/test_math.py::test_add - assert 3 == 4
========================= 1 failed, 2 passed in 0.02s ==========================
";

        for fmt in ["pytest", "auto"] {
            let res = tool
                .execute(json!({"text": bare_assert_log, "format": fmt}))
                .await
                .expect("execute bare assert");
            assert!(res.success, "{:?}", res.error);
            let parsed: Value = serde_json::from_str(&res.output).expect("json");
            assert_eq!(
                parsed["errors"], 1,
                "format={fmt} expected single merged error: {parsed}"
            );
            let diags = parsed["diagnostics"].as_array().expect("diagnostics array");
            assert_eq!(diags.len(), 1);
            assert_eq!(diags[0]["file"], "tests/test_math.py");
            assert_eq!(diags[0]["line"], 10);
            let msg = diags[0]["message"].as_str().expect("message");
            assert!(msg.contains("test_add"), "expected test_add in message: {msg}");
            assert!(
                msg.contains("assert 3 == 4"),
                "expected assert detail in message: {msg}"
            );
        }

        // Parametrized tests in the same file must remain distinct diagnostics.
        let param_log = "\
=================================== FAILURES ===================================
_________________________________ test_add[1] __________________________________
E       assert 1 == 2
tests/test_math.py:10: AssertionError
_________________________________ test_add[2] __________________________________
E       assert 2 == 3
tests/test_math.py:10: AssertionError
=========================== short test summary info ============================
FAILED tests/test_math.py::test_add[1] - assert 1 == 2
FAILED tests/test_math.py::test_add[2] - assert 2 == 3
";
        let res_param = tool
            .execute(json!({"text": param_log, "format": "pytest"}))
            .await
            .expect("execute parametrized");
        assert!(res_param.success, "{:?}", res_param.error);
        let parsed_param: Value = serde_json::from_str(&res_param.output).expect("json");
        assert_eq!(
            parsed_param["errors"], 2,
            "distinct parametrized cases must stay separate: {parsed_param}"
        );
    }
}
