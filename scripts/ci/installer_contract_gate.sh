#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
installer="$repo_root/install.sh"
release_workflow="$repo_root/.github/workflows/release.yml"
temp_dir="$(mktemp -d -t prx-installer-contract-XXXXXX)"
trap 'rm -rf "$temp_dir"' EXIT

fail() {
    echo "installer contract failure: $*" >&2
    exit 1
}

test -x "$installer" || fail "install.sh must be executable"
sh -n "$installer"
pwsh -NoProfile -Command "& { [void][scriptblock]::Create((Get-Content -Raw '$repo_root/install.ps1')) }" \
    2>/dev/null || {
    if command -v pwsh >/dev/null 2>&1; then
        fail "install.ps1 failed to parse"
    fi
    echo "pwsh unavailable; skipped PowerShell parse check"
}

for suffix in linux-amd64 linux-arm64 macos-amd64 macos-arm64 windows-amd64; do
    grep -q "prx-${suffix}" "$release_workflow" || fail "release workflow is missing prx-${suffix}"
done

# Ensure install.ps1 points users to the live `prx init --interactive` CLI subcommand.
grep -q "prx init --interactive" "$repo_root/install.ps1" \
    || fail "install.ps1 must recommend 'prx init --interactive'"
if grep -q "prx onboard" "$repo_root/install.ps1"; then
    fail "install.ps1 references removed 'prx onboard' subcommand"
fi

# Ensure Dockerfile BuildKit --mount flags always precede shell commands on RUN instructions
# (case-insensitive, optional leading whitespace, catching both continuation-line and same-line forms,
# honoring Dockerfile comment lines inside backslash-continued RUN instructions, and stripping
# single/double-quoted shell string literals before checking for unquoted --mount= tokens).
check_dockerfile_mounts() {
    awk '
        function strip_quoted(s,    k, len, ch, next_ch, out) {
            out = ""
            len = length(s)
            for (k = 1; k <= len; k++) {
                ch = substr(s, k, 1)
                if (in_sq) {
                    if (ch == "\047") {
                        in_sq = 0
                        out = out ch
                    }
                } else if (in_dq) {
                    if (ch == "\\") {
                        k++
                    } else if (ch == "\"") {
                        in_dq = 0
                        out = out ch
                    }
                } else {
                    if (ch == "\047") {
                        in_sq = 1
                        out = out ch
                    } else if (ch == "\"") {
                        in_dq = 1
                        out = out ch
                    } else if (ch == "\\" && k < len) {
                        next_ch = substr(s, k + 1, 1)
                        out = out ch next_ch
                        k++
                    } else {
                        out = out ch
                    }
                }
            }
            return out
        }
        /^[[:space:]]*[Rr][Uu][Nn][[:space:]]/ {
            in_run = 1
            seen_cmd = 0
            in_sq = 0
            in_dq = 0
            line = $0
            sub(/^[[:space:]]*[Rr][Uu][Nn][[:space:]]+/, "", line)
        }
        in_run && !/^[[:space:]]*[Rr][Uu][Nn][[:space:]]/ {
            if ($0 ~ /^[[:space:]]*#/) {
                next
            }
            line = $0
        }
        in_run {
            gsub(/\\[[:space:]]*$/, "", line)
            line = strip_quoted(line)
            n = split(line, toks, /[[:space:]]+/)
            for (i = 1; i <= n; i++) {
                tok = toks[i]
                if (tok == "" || tok ~ /^#/) {
                    if (tok ~ /^#/) break
                    continue
                }
                if (tok ~ /^--mount=/) {
                    if (seen_cmd) {
                        print "Dockerfile line " NR ": --mount appears after shell command" > "/dev/stderr"
                        exit 1
                    }
                } else if (tok ~ /^--[a-zA-Z]+=/ && !seen_cmd) {
                    # Valid RUN instruction flag before shell command (e.g., --network=none, --security=insecure)
                } else {
                    seen_cmd = 1
                }
            }
            if ($0 !~ /\\[[:space:]]*$/) {
                in_run = 0
                in_sq = 0
                in_dq = 0
            }
        }
    ' "$1"
}
check_dockerfile_mounts "$repo_root/Dockerfile" || fail "Dockerfile --mount placement invalid"

# Negative controls (R16-OBS-GATE-01 + R17-GATE-N2 + R18-GATE-N3): uppercase, lowercase, indented,
# and comment-interleaved bad --mount placements must fail.
cat >"$temp_dir/Dockerfile.bad-inline" <<'EOF'
FROM rust:1.100.1-slim
RUN mkdir -p out && --mount=type=cache,target=/tmp/cache echo bad
EOF
if check_dockerfile_mounts "$temp_dir/Dockerfile.bad-inline" 2>/dev/null; then
    fail "Dockerfile mount checker failed to reject same-line --mount after shell command"
fi

cat >"$temp_dir/Dockerfile.bad-lower" <<'EOF'
FROM rust:1.100.1-slim
run mkdir -p out && --mount=type=cache,target=/tmp/cache echo bad
EOF
if check_dockerfile_mounts "$temp_dir/Dockerfile.bad-lower" 2>/dev/null; then
    fail "Dockerfile mount checker failed to reject lowercase run with bad --mount"
fi

cat >"$temp_dir/Dockerfile.bad-indent" <<'EOF'
FROM rust:1.100.1-slim
  RUN mkdir -p out && \
      --mount=type=cache,target=/tmp/cache echo bad
EOF
if check_dockerfile_mounts "$temp_dir/Dockerfile.bad-indent" 2>/dev/null; then
    fail "Dockerfile mount checker failed to reject indented RUN with bad --mount"
fi

cat >"$temp_dir/Dockerfile.bad-comment-continuation" <<'EOF'
FROM rust:1.100.1-slim
RUN mkdir -p out && \
    # standalone comment inside continuation does not end RUN
    --mount=type=cache,target=/tmp/cache echo bad
EOF
if check_dockerfile_mounts "$temp_dir/Dockerfile.bad-comment-continuation" 2>/dev/null; then
    fail "Dockerfile mount checker failed to reject comment-interleaved continuation bad --mount"
fi

cat >"$temp_dir/Dockerfile.good-indent-lower" <<'EOF'
FROM rust:1.100.1-slim
  run --mount=type=cache,target=/tmp/cache mkdir -p out && echo ok
EOF
check_dockerfile_mounts "$temp_dir/Dockerfile.good-indent-lower" \
    || fail "Dockerfile mount checker rejected valid indented lowercase run --mount"

cat >"$temp_dir/Dockerfile.good-comment-continuation" <<'EOF'
FROM rust:1.100.1-slim
RUN --mount=type=cache,target=/tmp/cache \
    # standalone comment inside valid RUN continuation
    mkdir -p out && echo ok
EOF
check_dockerfile_mounts "$temp_dir/Dockerfile.good-comment-continuation" \
    || fail "Dockerfile mount checker rejected valid comment-interleaved RUN --mount"

cat >"$temp_dir/Dockerfile.good-quoted-mount-literal" <<'EOF'
FROM rust:1.100.1-slim
RUN printf '%s\n' '--mount=type=cache,target=/tmp/cache' "arg --mount=type=bind" "escaped \" --mount=type=secret"
EOF
check_dockerfile_mounts "$temp_dir/Dockerfile.good-quoted-mount-literal" \
    || fail "Dockerfile mount checker rejected quoted --mount string literal"

fixture_dir="$temp_dir/fixtures"
mock_bin="$temp_dir/mock-bin"
install_dir="$temp_dir/install/bin"
mkdir -p "$fixture_dir" "$mock_bin" "$temp_dir/archive"

cat >"$temp_dir/archive/prx" <<'EOF'
#!/bin/sh
echo "prx 9.9.9-test"
EOF
chmod +x "$temp_dir/archive/prx"
tar -czf "$fixture_dir/prx-linux-amd64.tar.gz" -C "$temp_dir/archive" prx
sha256sum "$fixture_dir/prx-linux-amd64.tar.gz" >"$fixture_dir/prx-linux-amd64.tar.gz.sha256"

cat >"$mock_bin/uname" <<'EOF'
#!/bin/sh
case "${1:-}" in
    -s) echo "${PRX_TEST_OS:-Linux}" ;;
    -m) echo "${PRX_TEST_ARCH:-x86_64}" ;;
    *) echo "${PRX_TEST_OS:-Linux}" ;;
esac
EOF

cat >"$mock_bin/ldd" <<'EOF'
#!/bin/sh
echo "${PRX_TEST_LDD:-ldd (GNU libc) 2.39}"
EOF

cat >"$mock_bin/rustc" <<'EOF'
#!/bin/sh
echo "rustc 1.96.0 (test)"
EOF

cat >"$mock_bin/curl" <<'EOF'
#!/bin/sh
set -eu
url=""
output=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o)
            output="$2"
            shift 2
            ;;
        http*)
            url="$1"
            shift
            ;;
        *)
            shift
            ;;
    esac
done
printf '%s\n' "$url" >>"$PRX_TEST_URL_LOG"
cp "$PRX_FIXTURE_DIR/$(basename "$url")" "$output"
EOF
chmod +x "$mock_bin/uname" "$mock_bin/ldd" "$mock_bin/rustc" "$mock_bin/curl"

export PRX_FIXTURE_DIR="$fixture_dir"
export PRX_TEST_URL_LOG="$temp_dir/urls.log"
test_path="$mock_bin:$PATH"

HOME="$temp_dir/home" PATH="$test_path" "$installer" \
    --version v9.9.9 \
    --install-dir "$install_dir" >"$temp_dir/install.out"

test -x "$install_dir/prx" || fail "installer did not create an executable"
grep -q "prx 9.9.9-test" "$temp_dir/install.out" || fail "installed binary was not verified"
grep -q "/releases/download/v9.9.9/prx-linux-amd64.tar.gz" "$temp_dir/urls.log" \
    || fail "exact-version asset URL is incorrect"

printf '%064d  %s\n' 0 "prx-linux-amd64.tar.gz" >"$fixture_dir/prx-linux-amd64.tar.gz.sha256"
if HOME="$temp_dir/home" PATH="$test_path" "$installer" \
    --version v9.9.9 \
    --install-dir "$temp_dir/tampered/bin" >"$temp_dir/tampered.out" 2>&1; then
    fail "installer accepted a bad checksum"
fi
test ! -e "$temp_dir/tampered/bin/prx" || fail "tampered archive was installed"

if HOME="$temp_dir/home" PATH="$test_path" PRX_TEST_ARCH="mips64" "$installer" \
    --version v9.9.9 \
    --install-dir "$temp_dir/unsupported/bin" >"$temp_dir/unsupported.out" 2>&1; then
    fail "installer accepted an unsupported architecture"
fi
grep -q "unsupported Linux architecture" "$temp_dir/unsupported.out" \
    || fail "unsupported-architecture error is not actionable"

if HOME="$temp_dir/home" PATH="$test_path" PRX_TEST_LDD="musl libc" "$installer" \
    --version v9.9.9 \
    --install-dir "$temp_dir/musl/bin" >"$temp_dir/musl.out" 2>&1; then
    fail "installer accepted a glibc binary on musl"
fi
grep -q "require glibc" "$temp_dir/musl.out" \
    || fail "musl error is not actionable"

if HOME="$temp_dir/home" PATH="$test_path" "$installer" \
    --source \
    --install-dir "$temp_dir/source/bin" >"$temp_dir/source.out" 2>&1; then
    fail "source installer accepted Rust older than 1.100.1"
fi
grep -q "Rust 1.100.1 or newer is required" "$temp_dir/source.out" \
    || fail "source Rust version error is not actionable"

echo "Installer contract gate passed."
