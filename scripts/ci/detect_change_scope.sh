#!/bin/bash
# OpenPRX CI change-scope classifier.
# Writes docs_only, docs_changed, rust_changed, workflow_changed, base_sha, and docs_files
# key-value entries to the file named by GITHUB_OUTPUT.
set -o errexit -o nounset -o pipefail

out_sink="${GITHUB_OUTPUT:?GITHUB_OUTPUT must be set}"
base_rev="${BASE_SHA:-}"

emit_scope_outputs() {
    local is_docs_only="$1"
    local has_docs="$2"
    local has_rust="$3"
    local has_workflow="$4"
    local resolved_base="$5"
    shift 5
    {
        printf 'docs_only=%s\n' "${is_docs_only}"
        printf 'docs_changed=%s\n' "${has_docs}"
        printf 'rust_changed=%s\n' "${has_rust}"
        printf 'workflow_changed=%s\n' "${has_workflow}"
        printf 'base_sha=%s\n' "${resolved_base}"
        printf 'docs_files<<EOF\n'
        if [[ "$#" -gt 0 ]]; then
            printf '%s\n' "$@"
        fi # end non-empty docs_files list
        printf 'EOF\n'
    } >>"${out_sink}"
} # end emit_scope_outputs

if [[ -z "${base_rev}" ]] || ! git cat-file -e "${base_rev}^{commit}" 2>/dev/null; then
    emit_scope_outputs "false" "false" "true" "false" ""
    exit 0 # fallback to full rust gate
fi # end missing base commit fallback

modified_paths="$(git diff --name-only "${base_rev}" HEAD || true)"
if [[ -z "${modified_paths}" ]]; then
    emit_scope_outputs "false" "false" "false" "false" "${base_rev}"
    exit 0 # empty diff
fi # end empty diff check

flag_docs_only="true"
flag_docs_changed="false"
flag_rust_changed="false"
flag_workflow_changed="false"
collected_docs=()

while IFS= read -r rel_path; do
    [[ -z "${rel_path}" ]] && continue

    if [[ "${rel_path}" == .github/workflows/* ]]; then
        flag_workflow_changed="true"
    fi # end workflow path check

    case "${rel_path}" in
        *.md|*.mdx|LICENSE|.github/pull_request_template.md)
            flag_docs_changed="true"
            collected_docs+=("${rel_path}")
            continue # doc lint target
            ;;
        docs/*|.markdownlint-cli2.yaml|.github/ISSUE_TEMPLATE/*)
            continue # non-rust doc metadata
            ;;
    esac # end documentation fast-path filter

    flag_docs_only="false"

    case "${rel_path}" in
        src/*|tests/*|benches/*|Cargo.toml|Cargo.lock|deny.toml|.dockerignore|build.rs|.github/workflows/ci-run.yml|.config/*|scripts/ci/*|scripts/bench/*)
            flag_rust_changed="true"
            ;;
    esac # end rust-impacting surface filter
done <<<"${modified_paths}" # end changed path iteration

if [[ "${#collected_docs[@]}" -gt 0 ]]; then
    emit_scope_outputs \
        "${flag_docs_only}" \
        "${flag_docs_changed}" \
        "${flag_rust_changed}" \
        "${flag_workflow_changed}" \
        "${base_rev}" \
        "${collected_docs[@]}"
else # zero collected doc files
    emit_scope_outputs \
        "${flag_docs_only}" \
        "${flag_docs_changed}" \
        "${flag_rust_changed}" \
        "${flag_workflow_changed}" \
        "${base_rev}"
fi # end final output write
