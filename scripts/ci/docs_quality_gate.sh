#!/bin/bash
# OpenPRX Markdown lint gate with changed-line filtering when BASE_SHA is available.
set -o errexit -o nounset -o pipefail

diff_base="${BASE_SHA:-}"
explicit_doc_list="${DOCS_FILES:-}"

if [[ -z "${diff_base}" ]] && git rev-parse --verify origin/main >/dev/null 2>&1; then
    diff_base="$(git merge-base origin/main HEAD)"
fi # end origin/main merge-base lookup

if [[ -z "${explicit_doc_list}" ]] && [[ -n "${diff_base}" ]] && git cat-file -e "${diff_base}^{commit}" 2>/dev/null; then
    explicit_doc_list="$(
        git diff --name-only "${diff_base}" HEAD | awk '
            /\.mdx?$/ || $0 == "LICENSE" || $0 == ".github/pull_request_template.md" { print $0 }
        '
    )"
fi # end git diff doc discovery

if [[ -z "${explicit_doc_list}" ]]; then
    printf '[prx-docs-gate] zero documentation files modified; gate skipped.\n'
    exit 0 # nothing to lint
fi # end empty doc list exit

if [[ -z "${diff_base}" ]] || ! git cat-file -e "${diff_base}^{commit}" 2>/dev/null; then
    printf '[prx-docs-gate] BASE_SHA unavailable; linting full documentation files.\n'
    diff_base=""
fi # end base commit validation

present_docs=()
while IFS= read -r candidate_doc; do
    if [[ -n "${candidate_doc}" && -f "${candidate_doc}" ]]; then
        present_docs+=("${candidate_doc}")
    fi # end file existence check
done <<<"${explicit_doc_list}" # end doc path normalization

if [[ "${#present_docs[@]}" -eq 0 ]]; then
    printf '[prx-docs-gate] zero on-disk documentation files remain to lint.\n'
    exit 0 # all deleted
fi # end on-disk count check

linter_argv=()
if type -P npx >/dev/null 2>&1; then
    linter_argv=(npx --yes markdownlint-cli2@0.20.0)
elif type -P markdownlint-cli2 >/dev/null 2>&1; then # local binary fallback
    linter_argv=(markdownlint-cli2)
else # missing markdownlint-cli2
    printf 'error: markdownlint-cli2 (or npx) is required for docs_quality_gate.sh\n' >&2
    exit 1 # missing linter
fi # end linter command selection

printf '[prx-docs-gate] running markdownlint on: %s\n' "${present_docs[*]}"

raw_lint_log="$(mktemp -t prx-mdlint-raw.XXXXXX)"
ranges_json="$(mktemp -t prx-mdlint-ranges.XXXXXX)"
summary_log="$(mktemp -t prx-mdlint-summary.XXXXXX)"
trap 'rm -f "${raw_lint_log}" "${ranges_json}" "${summary_log}"' EXIT

lint_rc=0
"${linter_argv[@]}" "${present_docs[@]}" >"${raw_lint_log}" 2>&1 || lint_rc=$?

if [[ "${lint_rc}" -eq 0 ]]; then
    cat "${raw_lint_log}"
    exit 0 # zero markdownlint errors
fi # end clean lint exit

if [[ -z "${diff_base}" ]]; then
    cat "${raw_lint_log}"
    exit "${lint_rc}" # full-file lint failure
fi # end full-file lint failure exit

filter_rc=0
python3 - "${diff_base}" "${raw_lint_log}" "${present_docs[@]}" >"${summary_log}" <<'EOF_PY' || filter_rc=$?
import json, re, subprocess, sys

base_rev, lint_log_path, doc_targets = sys.argv[1], sys.argv[2], sys.argv[3:]
hunk_header_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
diag_line_re = re.compile(r"^(.+?):(\d+)\s+error\s+(MD\d+(?:/[^\s]+)?)\s+(.*)$")

touched_spans: dict[str, list[tuple[int, int]]] = {}
for rel_doc in doc_targets:
    diff_proc = subprocess.run(
        ["git", "diff", "--unified=0", base_rev, "HEAD", "--", rel_doc],
        check=False, capture_output=True, text=True,
    )
    spans: list[tuple[int, int]] = []
    for patch_row in diff_proc.stdout.splitlines():
        hit = hunk_header_re.match(patch_row)
        if hit:
            first_ln = int(hit.group(1))
            span_len = int(hit.group(2) or "1")
            if span_len > 0:
                spans.append((first_ln, first_ln + span_len - 1))
    touched_spans[rel_doc] = spans

introduced_errors: list[str] = []
preexisting_errors: list[str] = []
unparsed_rows: list[str] = []

with open(lint_log_path, "r", encoding="utf-8", errors="replace") as handle:
    for raw_row in handle:
        clean_row = raw_row.rstrip("\n")
        parsed = diag_line_re.match(clean_row)
        if not parsed:
            unparsed_rows.append(clean_row)
            continue  # unstructured row
        doc_name, ln_text, rule_id, detail = parsed.groups()
        ln_num = int(ln_text)
        formatted = f"{doc_name}:{ln_num} {rule_id} {detail}"
        if any(lo <= ln_num <= hi for lo, hi in touched_spans.get(doc_name, [])):
            introduced_errors.append(formatted)
        else:  # outside diff ranges
            preexisting_errors.append(formatted)

if preexisting_errors:
    print("Pre-existing Markdown lint findings outside touched lines (non-blocking):")
    for item in preexisting_errors:
        print(f"  * {item}")

if introduced_errors:
    print("Markdown lint violations on touched lines (blocking):")
    for item in introduced_errors:
        print(f"  * {item}")
    print(f"Total blocking Markdown violations: {len(introduced_errors)}")
    raise SystemExit(1)

if preexisting_errors:
    print("Zero Markdown lint violations on touched lines.")
    raise SystemExit(0)

for row in unparsed_rows:
    print(row)
if any(row.strip() for row in unparsed_rows):
    print("markdownlint-cli2 failed without structured MD diagnostics; failing closed.")
    raise SystemExit(2)

print("Zero Markdown lint violations on touched lines.")
EOF_PY

cat "${summary_log}"
exit "${filter_rc}"
