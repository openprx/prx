#!/bin/bash
# Verify repository .dockerignore rules keep sensitive and non-build files out of Docker context.
set -o errexit -o nounset -o pipefail

here_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${here_dir}/.." && pwd)"
ignore_file="${repo_root}/.dockerignore"

ok_total=0
err_total=0

record_ok() {
    printf '[PASS] %s\n' "$1"
    ok_total=$((ok_total + 1))
} # end record_ok

record_err() {
    printf '[FAIL] %s\n' "$1" >&2
    err_total=$((err_total + 1))
} # end record_err

printf '== OpenPRX .dockerignore verification ==\n'
if [[ -f "${ignore_file}" ]]; then
    record_ok ".dockerignore is present"
else # missing file
    record_err ".dockerignore is missing at ${ignore_file}"
    exit 1 # missing .dockerignore
fi # end presence check

required_ignore_rules=(
    .git .githooks target docs examples tests
    '*.md' '*.png' '*.db' '*.db-journal'
    .DS_Store .github deny.toml LICENSE .env '.tmp_*'
)

for required_rule in "${required_ignore_rules[@]}"; do
    if grep -Fq "${required_rule}" "${ignore_file}" 2>/dev/null; then
        record_ok "rule excludes ${required_rule}"
    else # rule absent
        record_err "missing required exclusion rule: ${required_rule}"
    fi # end rule check
done # end required rules loop

retained_build_inputs=(Cargo.toml Cargo.lock src)

for build_input in "${retained_build_inputs[@]}"; do
    if grep -qE "^${build_input}/?$" "${ignore_file}" 2>/dev/null; then
        record_err "essential build input excluded by mistake: ${build_input}"
    else # retained
        record_ok "build input retained: ${build_input}"
    fi # end retained check
done # end retained inputs loop

trailing_ws_hits=0
while IFS= read -r raw_entry || [[ -n "${raw_entry}" ]]; do
    [[ -z "${raw_entry}" || "${raw_entry}" == \#* ]] && continue # skip comment/blank
    if [[ "${raw_entry}" =~ [[:space:]]$ ]]; then
        record_err "rule contains trailing whitespace: '${raw_entry}'"
        trailing_ws_hits=$((trailing_ws_hits + 1))
    fi # end whitespace check
done <"${ignore_file}" # end line syntax scan

if [[ "${trailing_ws_hits}" -eq 0 ]]; then
    record_ok "zero active directives carry trailing whitespace"
fi # end clean whitespace report

cd "${repo_root}"
all_file_count="$(find . -type f | wc -l | tr -d ' ')"
filtered_file_count="$(
    find . -type f \
        -not -path './.git/*' -not -path './.githooks/*' -not -path './target/*' \
        -not -path './docs/*' -not -path './examples/*' -not -path './tests/*' \
        -not -path './.github/*' \
        -not -name '*.md' -not -name '*.png' -not -name '*.svg' \
        -not -name '*.db' -not -name '*.db-journal' -not -name '.DS_Store' \
        -not -name 'deny.toml' -not -name 'LICENSE' -not -name '.env' -not -name '.env.*' \
        2>/dev/null | wc -l | tr -d ' '
)"

printf 'Repository files: %s | Simulated Docker context files: %s\n' "${all_file_count}" "${filtered_file_count}"
if [[ "${filtered_file_count}" -lt "${all_file_count}" ]]; then
    record_ok "Docker build context shrinks repository file set (${filtered_file_count} < ${all_file_count})"
else # no reduction
    record_err "Docker build context did not shrink repository file set"
fi # end context reduction check

if grep -qE '^\.git/?$' "${ignore_file}"; then
    record_ok ".git metadata excluded from build context"
else # .git leaked
    record_err ".git metadata is not excluded"
fi # end .git security check

if grep -qE '^\*\.db/?$' "${ignore_file}"; then
    record_ok "SQLite *.db state files excluded from build context"
else # *.db leaked
    record_err "SQLite *.db pattern is not excluded"
fi # end sqlite security check

printf 'Summary: %d passed, %d failed\n' "${ok_total}" "${err_total}"
if [[ "${err_total}" -gt 0 ]]; then
    exit 1 # validation failed
fi # end failure exit
