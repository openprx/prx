#!/usr/bin/python3
"""Extract newly added HTTP(S) and repository-local links from documentation diffs."""

import argparse, os, pathlib, re, subprocess, sys

MARKDOWN_EXT_PATTERN = re.compile(r"\.mdx?$")
RAW_HTTP_PATTERN = re.compile(r"https?://[^\s<>'\"]+")
MD_INLINE_TARGET_PATTERN = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
MD_REF_DEF_PATTERN = re.compile(r"^\s*\[[^\]]+\]:\s*(\S+)")
EXTRA_DOC_TARGETS = frozenset({"LICENSE", ".github/pull_request_template.md"})
RIGHT_STRIP_CHARS = ").,;:!?]}'\""


def git_query(cmd_args: list[str]) -> subprocess.CompletedProcess[str]:
    """Run a read-only git command and return its completed process."""
    return subprocess.run(["git", *cmd_args], check=False, capture_output=True, text=True)


def has_commit_object(revision: str) -> bool:
    """Return True when revision resolves to a valid git commit."""
    return bool(revision) and git_query(["cat-file", "-e", f"{revision}^{{commit}}"]).returncode == 0


def resolve_diff_base(requested_base: str) -> str:
    """Use requested_base when valid, otherwise fall back to merge-base with origin/main."""
    if has_commit_object(requested_base):
        return requested_base
    if git_query(["rev-parse", "--verify", "origin/main"]).returncode != 0:
        return ""  # origin/main absent
    merged = git_query(["merge-base", "origin/main", "HEAD"]).stdout.strip()
    return merged if has_commit_object(merged) else ""


def resolve_doc_candidates(base_rev: str, raw_list: str) -> list[str]:
    """Determine which documentation files should be scanned for added links."""
    explicit = [entry.strip() for entry in raw_list.splitlines() if entry.strip()]
    if explicit:
        return explicit
    if not base_rev:
        return []  # no base revision
    diff_out = git_query(["diff", "--name-only", base_rev, "HEAD"]).stdout
    matched: list[str] = []
    for raw_entry in diff_out.splitlines():
        candidate = raw_entry.strip()
        if candidate and (MARKDOWN_EXT_PATTERN.search(candidate) or candidate in EXTRA_DOC_TARGETS):
            matched.append(candidate)
    return matched


def canonicalize_destination(raw_dest: str, doc_relpath: str) -> str | None:
    """Normalize a Markdown link destination into either a URL or repo-relative path."""
    cleaned = raw_dest.strip()
    if cleaned.startswith("<") and cleaned.endswith(">"):
        cleaned = cleaned[1:-1].strip()
    if " " in cleaned:
        cleaned = cleaned.split()[0].strip()
    if not cleaned or cleaned.startswith("#"):
        return None  # fragment-only or empty
    if cleaned.lower().startswith(("mailto:", "tel:", "javascript:")):
        return None  # non-document scheme
    if cleaned.startswith(("http://", "https://")):
        return cleaned.rstrip(RIGHT_STRIP_CHARS)
    local_part = cleaned.split("#", 1)[0].split("?", 1)[0]
    if not local_part:
        return None  # query/anchor only
    if local_part.startswith("/"):
        normed = local_part.lstrip("/")
    else:  # resolve relative to source document directory
        parent_dir = os.path.dirname(doc_relpath) or "."
        normed = os.path.normpath(os.path.join(parent_dir, local_part))
    return None if normed in {"", "."} else normed


def scan_line_for_links(line_text: str, doc_relpath: str) -> list[str]:
    """Extract all URLs and normalized Markdown destinations from a single added line."""
    found: list[str] = []
    for http_hit in RAW_HTTP_PATTERN.findall(line_text):
        trimmed_url = http_hit.rstrip(RIGHT_STRIP_CHARS)
        if trimmed_url:
            found.append(trimmed_url)
    for inline_hit in MD_INLINE_TARGET_PATTERN.findall(line_text):
        resolved_inline = canonicalize_destination(inline_hit, doc_relpath)
        if resolved_inline:
            found.append(resolved_inline)
    ref_hit = MD_REF_DEF_PATTERN.match(line_text)
    if ref_hit:
        resolved_ref = canonicalize_destination(ref_hit.group(1), doc_relpath)
        if resolved_ref:
            found.append(resolved_ref)
    return found


def read_added_lines(base_rev: str, doc_relpath: str) -> list[str]:
    """Read only added diff lines when base_rev exists, or full file lines otherwise."""
    if base_rev:
        patch = git_query(["diff", "--unified=0", base_rev, "HEAD", "--", doc_relpath]).stdout
        return [
            row[1:]
            for row in patch.splitlines()
            if row.startswith("+") and not row.startswith("+++")
        ]
    disk_file = pathlib.Path(doc_relpath)
    if not disk_file.is_file():
        return []  # file missing on disk
    return disk_file.read_text(encoding="utf-8", errors="ignore").splitlines()


def cli_entry() -> int:
    """Parse CLI arguments and write deduplicated link targets to the output file."""
    arg_parser = argparse.ArgumentParser(description="Extract links added in changed documentation.")
    arg_parser.add_argument("--base", default="", help="Git base commit SHA for diffing.")
    arg_parser.add_argument("--docs-files", default="", help="Newline-delimited documentation paths.")
    arg_parser.add_argument("--output", required=True, help="Destination path for extracted links.")
    parsed = arg_parser.parse_args()

    effective_base = resolve_diff_base(parsed.base)
    candidate_paths = resolve_doc_candidates(effective_base, parsed.docs_files)
    present_docs = [rel for rel in candidate_paths if pathlib.Path(rel).is_file()]
    out_file = pathlib.Path(parsed.output)

    if not present_docs:
        out_file.write_text("", encoding="utf-8")
        print("No documentation files present for link extraction.")
        return int(0)

    ordered_links: list[str] = []
    visited: set[str] = set()
    for rel_doc in present_docs:
        for added_row in read_added_lines(effective_base, rel_doc):
            for extracted in scan_line_for_links(added_row, rel_doc):
                if extracted not in visited:
                    visited.add(extracted)
                    ordered_links.append(extracted)

    payload = ("\n".join(ordered_links) + "\n") if ordered_links else ""
    out_file.write_text(payload, encoding="utf-8")
    print(f"Extracted {len(ordered_links)} unique link(s) across {len(present_docs)} file(s).")
    return int(0)


if __name__ == "__main__": raise SystemExit(cli_entry())
