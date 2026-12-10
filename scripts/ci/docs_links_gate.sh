#!/bin/bash
# OpenPRX documentation link verification gate (added links only, offline mode).
set -o errexit -o nounset -o pipefail

diff_base="${BASE_SHA:-}"
explicit_docs="${DOCS_FILES:-}"

extracted_targets="$(mktemp -t prx-doc-links.XXXXXX)"
trap 'rm -f "${extracted_targets}"' EXIT

python3 scripts/ci/collect_changed_links.py --base "${diff_base}" --docs-files "${explicit_docs}" --output "${extracted_targets}"

if [[ ! -s "${extracted_targets}" ]]; then
    printf '[prx-links-gate] zero newly added links in modified documentation lines.\n'
    exit 0 # clean empty set
fi # end empty link list check

if ! type -P lychee >/dev/null 2>&1; then
    printf 'error: lychee binary not found in PATH (install with: cargo install lychee)\n' >&2
    exit 1 # missing tool
fi # end lychee presence check

printf '[prx-links-gate] verifying extracted links offline via lychee\n'
lychee --offline --no-progress --format detailed "${extracted_targets}"
