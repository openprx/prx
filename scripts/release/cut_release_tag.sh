#!/bin/bash
# Cut an annotated OpenPRX release tag after verifying version and origin/main alignment.
set -o errexit -o nounset -o pipefail

print_help() {
    cat <<'EOF_HELP'
Synopsis: scripts/release/cut_release_tag.sh <vX.Y.Z[-suffix]> [--push]

Create an annotated OpenPRX release tag on the active checkout after verifying:
  1. Tag syntax conforms to vX.Y.Z (with optional pre-release suffix).
  2. Git working tree has zero modified, staged, or untracked files.
  3. Cargo.toml [package] version matches the requested tag version.
  4. Local HEAD equals freshly fetched origin/main.
  5. Neither local refs nor origin already carry the tag.

Flags:
  --push   Push the newly created tag to origin immediately.
EOF_HELP
} # end print_help

if [[ "$#" -lt 1 || "$#" -gt 2 ]]; then
    print_help
    exit 1 # bad argument count
fi # end argument count check

release_tag="$1"
should_push="no"
if [[ "$#" -eq 2 ]]; then
    if [[ "${2}" != "--push" ]]; then # only --push accepted as second arg
        print_help
        exit 1 # invalid flag
    fi # end flag validation
    should_push="yes"
fi # end optional second argument check

tag_regex='^v[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$'
if [[ ! "${release_tag}" =~ ${tag_regex} ]]; then
    printf 'error: invalid release tag "%s" (expected vX.Y.Z or vX.Y.Z-suffix)\n' "${release_tag}" >&2
    exit 1 # malformed semver tag
fi # end tag format check

if [[ "$(git rev-parse --is-inside-work-tree 2>/dev/null || printf 'false')" != "true" ]]; then
    printf 'error: cut_release_tag.sh must be executed inside a git worktree\n' >&2
    exit 1 # outside git repository
fi # end git worktree check

if [[ -n "$(git status --porcelain --untracked-files=normal)" ]]; then
    printf 'error: git working tree contains uncommitted or untracked changes\n' >&2
    exit 1 # dirty working tree
fi # end clean working tree check

manifest_ver="$(
    awk -F'"' '
        /^\[package\]$/ { pkg_section = 1; next }
        /^\[/ { pkg_section = 0 }
        pkg_section && /^version = / { print $2; exit }
    ' Cargo.toml
)"
if [[ "${release_tag}" != "v${manifest_ver}" ]]; then
    printf 'error: tag %s disagrees with Cargo.toml version %s\n' "${release_tag}" "${manifest_ver}" >&2
    exit 1 # version mismatch
fi # end Cargo.toml version match check

printf '[prx-release] refreshing origin/main and remote tags...\n'
git fetch --tags --quiet origin main

local_head="$(git rev-parse HEAD)"
remote_main="$(git rev-parse origin/main)"
if [[ "${local_head}" != "${remote_main}" ]]; then
    printf 'error: local HEAD (%s) differs from origin/main (%s)\n' "${local_head}" "${remote_main}" >&2
    exit 1 # head not at origin/main
fi # end origin/main equality check

if git show-ref --tags --verify --quiet "refs/tags/${release_tag}"; then
    printf 'error: local tag %s already exists\n' "${release_tag}" >&2
    exit 1 # duplicate local tag
fi # end local tag collision check

if git ls-remote --exit-code --tags origin "refs/tags/${release_tag}" >/dev/null 2>&1; then
    printf 'error: remote tag %s already exists on origin\n' "${release_tag}" >&2
    exit 1 # duplicate remote tag
fi # end remote tag collision check

git tag -a "${release_tag}" -m "prx ${release_tag}"
printf '[prx-release] annotated tag created: %s\n' "${release_tag}"

if [[ "${should_push}" == "yes" ]]; then
    git push origin "${release_tag}"
    printf '[prx-release] pushed %s to origin (.github/workflows/release.yml triggered)\n' "${release_tag}"
else # local tag only
    printf '[prx-release] push when ready via: git push origin %s\n' "${release_tag}"
fi # end push branch
