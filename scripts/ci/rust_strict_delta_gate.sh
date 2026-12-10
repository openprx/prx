#!/bin/bash
# OpenPRX single-pass Clippy gate:
#   - `clippy::correctness` and rustc errors fail across the entire crate.
#   - All remaining Clippy warnings fail when their span intersects lines touched since BASE_SHA.
#   - Optional extra cargo flags (e.g. `--all-features`) are passed via CLIPPY_CARGO_ARGS.
set -o errexit -o nounset -o pipefail

extra_cargo_flags="${CLIPPY_CARGO_ARGS:-}"
diff_base="${BASE_SHA:-}"
explicit_rust_list="${RUST_FILES:-}"

if [[ -z "${diff_base}" ]] && git rev-parse --verify origin/main >/dev/null 2>&1; then
    diff_base="$(git merge-base origin/main HEAD)"
fi # end origin/main merge-base resolution

if [[ -z "${diff_base}" ]] && git rev-parse --verify HEAD~1 >/dev/null 2>&1; then
    diff_base="$(git rev-parse HEAD~1)"
fi # end HEAD~1 fallback resolution

if [[ -z "${diff_base}" ]] || ! git cat-file -e "${diff_base}^{commit}" 2>/dev/null; then
    printf 'error: valid BASE_SHA commit required for rust_strict_delta_gate.sh\n' >&2
    exit 1 # invalid base commit
fi # end base commit verification

if [[ -z "${explicit_rust_list}" ]]; then
    explicit_rust_list="$(git diff --name-only "${diff_base}" HEAD | awk '/\.rs$/ { print $0 }')"
fi # end touched Rust file discovery

present_rs_files=()
while IFS= read -r rs_candidate; do
    if [[ -n "${rs_candidate}" && -f "${rs_candidate}" ]]; then
        present_rs_files+=("${rs_candidate}")
    fi # end on-disk Rust file check
done <<<"${explicit_rust_list}" # end Rust path loop

printf '[prx-strict-delta] changed Rust sources: %s\n' "${present_rs_files[*]:-none}"

spans_json="$(mktemp -t prx-clippy-spans.XXXXXX)"
clippy_ndjson="$(mktemp -t prx-clippy-json.XXXXXX)"
clippy_errlog="$(mktemp -t prx-clippy-stderr.XXXXXX)"
verdict_log="$(mktemp -t prx-clippy-verdict.XXXXXX)"
trap 'rm -f "${spans_json}" "${clippy_ndjson}" "${clippy_errlog}" "${verdict_log}"' EXIT

python3 - "${diff_base}" ${present_rs_files[@]+"${present_rs_files[@]}"} >"${spans_json}" <<'EOF_SPANS'
import json, re, subprocess, sys

base_rev, target_paths = sys.argv[1], sys.argv[2:]
hunk_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
span_map: dict[str, list[list[int]]] = {}

for rel_rs in target_paths:
    diff_out = subprocess.run(
        ["git", "diff", "--unified=0", base_rev, "HEAD", "--", rel_rs],
        check=False, capture_output=True, text=True,
    ).stdout
    intervals: list[list[int]] = []
    for row in diff_out.splitlines():
        hit = hunk_re.match(row)
        if hit:
            first_ln = int(hit.group(1))
            length = int(hit.group(2) or "1")
            if length > 0:
                intervals.append([first_ln, first_ln + length - 1])
    span_map[rel_rs] = intervals

print(json.dumps(span_map))
EOF_SPANS

extra_argv=()
if [[ -n "${extra_cargo_flags}" ]]; then
    read -r -a extra_argv <<<"${extra_cargo_flags}"
fi # end extra cargo flags split

clippy_status=0
cargo clippy --quiet --locked --all-targets \
    ${extra_argv[@]+"${extra_argv[@]}"} \
    --message-format=json -- -D clippy::correctness \
    >"${clippy_ndjson}" 2>"${clippy_errlog}" || clippy_status=$?

verdict_status=0
python3 - "${clippy_ndjson}" "${spans_json}" "${clippy_status}" >"${verdict_log}" <<'EOF_EVAL' || verdict_status=$?
import json, pathlib, sys

ndjson_path, spans_path, raw_rc = sys.argv[1], sys.argv[2], int(sys.argv[3])
touched_map = json.loads(pathlib.Path(spans_path).read_text(encoding="utf-8"))
workspace_root = pathlib.Path.cwd().resolve()


def to_repo_posix(raw_file: str) -> str:
    candidate = pathlib.Path(raw_file)
    if candidate.is_absolute():
        try:  # relativize against workspace
            return candidate.resolve().relative_to(workspace_root).as_posix()
        except ValueError:
            return candidate.as_posix()
    return candidate.as_posix()


hard_failures: list[str] = []
untouched_warnings: list[str] = []
spanless_messages: list[str] = []
parsed_diags = 0

with open(ndjson_path, "r", encoding="utf-8", errors="ignore") as stream:
    for raw_record in stream:
        stripped = raw_record.strip()
        if not stripped:
            continue  # blank stream row
        try:  # decode compiler json event
            event = json.loads(stripped)
        except ValueError:
            continue  # non-json line
        if event.get("reason") != "compiler-message":
            continue  # build-script or artifact event
        diag = event.get("message") or {}
        severity = diag.get("level")
        if severity not in {"warning", "error"}:
            continue  # note or help record
        code_field = diag.get("code")
        lint_name = code_field.get("code") if isinstance(code_field, dict) else None
        summary = diag.get("message", "")
        all_spans = diag.get("spans") or []
        primary_spans = [sp for sp in all_spans if sp.get("is_primary")] or all_spans

        locations: list[tuple[str, int, int]] = []
        for sp in primary_spans:
            fname, start_ln, end_ln = sp.get("file_name"), sp.get("line_start"), sp.get("line_end")
            if fname and start_ln is not None:
                locations.append((to_repo_posix(fname), int(start_ln), int(end_ln or start_ln)))

        if not locations:
            spanless_messages.append(f"{severity.upper()} {lint_name or '-'} {summary}")
            continue  # diagnostic carries zero file spans

        hits_delta = False
        anchor_file, anchor_ln, _ = locations[0]
        for rel_file, lo_ln, hi_ln in locations:
            for span_lo, span_hi in touched_map.get(rel_file, []):
                if hi_ln >= span_lo and lo_ln <= span_hi:
                    hits_delta = True
                    anchor_file, anchor_ln = rel_file, lo_ln
                    break  # matched diff interval
            if hits_delta:
                break  # matched span

        formatted_diag = f"{anchor_file}:{anchor_ln} {severity.upper()} {lint_name or '-'} {summary}"
        parsed_diags += 1
        if severity == "error" or hits_delta:
            hard_failures.append(formatted_diag)
        else:  # pre-existing warning outside diff
            untouched_warnings.append(formatted_diag)

if untouched_warnings:
    print("Non-blocking baseline lint warnings outside touched lines:")
    for item in untouched_warnings:
        print(f"  * {item}")

if hard_failures:
    print("Blocking lint/compiler diagnostics on touched lines or correctness rules:")
    for item in hard_failures:
        print(f"  * {item}")
    print(f"Total blocking diagnostics: {len(hard_failures)}")
    raise SystemExit(1)

if parsed_diags > 0 or raw_rc == 0:
    print("Zero blocking Clippy diagnostics on touched Rust lines.")
    raise SystemExit(0)

if spanless_messages:
    print("Clippy failed with unattributed diagnostics; failing closed:")
    for item in spanless_messages[:20]:
        print(f"  * {item}")
    raise SystemExit(2)

print("Clippy exited non-zero with zero structured compiler diagnostics; failing closed.")
raise SystemExit(2)
EOF_EVAL

cat "${verdict_log}"

if [[ -s "${clippy_errlog}" ]]; then
    printf '[prx-strict-delta] cargo clippy stderr:\n'
    cat "${clippy_errlog}"
fi # end stderr dump

exit "${verdict_status}"
