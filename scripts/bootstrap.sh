#!/bin/bash
# OpenPRX source, prebuilt-release, and containerized developer bootstrap tool.
set -o errexit -o nounset -o pipefail

log_step() { printf '[prx-bootstrap] %s\n' "$*"; }
log_warn() { printf '[prx-bootstrap] warning: %s\n' "$*" >&2; }
log_err() { printf '[prx-bootstrap] error: %s\n' "$*" >&2; }

show_help() {
    cat <<'EOF_USAGE'
OpenPRX Bootstrap & Developer Setup

Synopsis:
  ./scripts/bootstrap.sh [flags]

Flags:
  --guided                   Launch interactive setup prompts
  --no-guided                Run non-interactively without setup prompts
  --docker                   Build/run OpenPRX inside Docker and execute init
  --install-system-deps      Install OS native build packages (Linux / macOS)
  --install-rust             Install Rust toolchain via verified rustup-init
  --prefer-prebuilt          Attempt verified GitHub release binary before compiling
  --prebuilt-only            Require prebuilt GitHub release binary (do not compile)
  --force-source-build       Always compile from Rust source
  --init                     Execute `prx init` once installation finishes
  --interactive-init         Execute `prx init --interactive` after installation
  --api-key <secret>         Provider API token for non-interactive `prx init`
  --provider <name>          Provider identifier for `prx init` (default: openrouter)
  --model <name>             Optional default model identifier for `prx init`
  --build-first              Run `cargo build --release --locked` prior to install
  --skip-build               Omit separate `cargo build --release --locked` step
  --skip-install             Omit `cargo install --path . --force --locked` step
  -h, --help                 Print this usage reference

Environment overrides:
  PRX_DOCKER_DATA_DIR        Host directory mounted at /prx-data in --docker mode
  PRX_DOCKER_IMAGE           Container image tag built/run in --docker mode (default: prx-bootstrap:local)
  PRX_API_KEY                Fallback API key when --api-key is omitted
  PRX_PROVIDER               Fallback provider ID when --provider is omitted (default: openrouter)
  PRX_MODEL                  Fallback model ID when --model is omitted
  PRX_BOOTSTRAP_MIN_RAM_MB   RAM floor (MiB) before auto-preferring prebuilt binary (default: 2048)
  PRX_BOOTSTRAP_MIN_DISK_MB  Free disk floor (MiB) before auto-preferring prebuilt binary (default: 6144)
  PRX_DISABLE_ALPINE_AUTO_DEPS
                             Set to 1 to skip automatic apk build prerequisite installation
EOF_USAGE
} # end show_help

has_bin() { command -v "$1" >/dev/null 2>&1; }

sha256_hex() {
    local target_file="$1"
    if has_bin sha256sum; then
        sha256sum "${target_file}" | awk '{print tolower($1)}'
    elif has_bin shasum; then # macOS / BSD shasum
        shasum -a 256 "${target_file}" | awk '{print tolower($1)}'
    else # missing hash utility
        log_err "missing sha256sum and shasum; unable to verify artifact digest"
        return 1 # missing hash binary
    fi # end hash tool selection
} # end sha256_hex

check_sidecar_digest() {
    local payload_file="$1"
    local sidecar_file="$2"
    if [[ ! -f "${sidecar_file}" ]]; then
        log_err "digest sidecar does not exist: ${sidecar_file}"
        return 1 # missing sidecar
    fi # end sidecar presence check
    local want_hex got_hex
    want_hex="$(awk '{print tolower($1)}' "${sidecar_file}")"
    if [[ "${#want_hex}" -ne 64 ]]; then
        log_err "invalid 64-hex SHA-256 entry in ${sidecar_file}"
        return 1 # malformed hex
    fi # end expected digest format check
    got_hex="$(sha256_hex "${payload_file}")"
    if [[ -z "${got_hex}" || "${got_hex}" != "${want_hex}" ]]; then
        log_err "SHA-256 verification failed for $(basename "${payload_file}") (expected ${want_hex}, got ${got_hex:-empty})"
        return 1 # digest mismatch
    fi # end digest comparison
    log_step "verified SHA-256 digest for $(basename "${payload_file}")"
} # end check_sidecar_digest

detect_ram_mib() {
    local sys_kernel
    sys_kernel="$(uname -s)"
    case "${sys_kernel}" in
        Linux) # procfs meminfo
            [[ -r /proc/meminfo ]] && awk '/^MemTotal:/ { printf "%d\n", $2 / 1024 }' /proc/meminfo
            ;;
        Darwin) # macos hw.memsize
            if has_bin sysctl; then
                local raw_bytes
                raw_bytes="$(sysctl -n hw.memsize 2>/dev/null || true)"
                [[ "${raw_bytes}" =~ ^[0-9]+$ ]] && printf '%d\n' "$((raw_bytes / 1048576))"
            fi # end sysctl check
            ;;
    esac # end OS RAM probe
} # end detect_ram_mib

detect_free_disk_mib() {
    local probe_dir="${1:-.}"
    local avail_kib
    avail_kib="$(df -Pk "${probe_dir}" 2>/dev/null | awk 'NR == 2 { print $4 }')"
    [[ "${avail_kib}" =~ ^[0-9]+$ ]] && printf '%d\n' "$((avail_kib / 1024))" || true
} # end detect_free_disk_mib

resolve_prebuilt_target() {
    local kernel_name cpu_name
    kernel_name="$(uname -s)"
    cpu_name="$(uname -m)"

    if [[ "${kernel_name}" == "Linux" ]]; then
        if [[ -f /etc/alpine-release ]] || { has_bin ldd && ldd --version 2>&1 | grep -qi musl; }; then
            log_warn "release archives link against glibc; musl/Alpine systems require --force-source-build"
            return 1 # musl unsupported by prebuilt
        fi # end musl check
    fi # end Linux libc check

    case "${kernel_name}/${cpu_name}" in
        Linux/x86_64) printf 'linux-amd64\n' ;;
        Linux/aarch64|Linux/arm64) printf 'linux-arm64\n' ;;
        Darwin/x86_64) printf 'macos-amd64\n' ;;
        Darwin/arm64|Darwin/aarch64) printf 'macos-arm64\n' ;;
        *) return 1 ;; # unsupported target
    esac # end platform mapping
} # end resolve_prebuilt_target

host_below_build_thresholds() {
    local dir_to_check="${1:-.}"
    local floor_ram="${PRX_BOOTSTRAP_MIN_RAM_MB:-2048}"
    local floor_disk="${PRX_BOOTSTRAP_MIN_DISK_MB:-6144}"
    local host_ram host_disk constrained="no"
    host_ram="$(detect_ram_mib || true)"
    host_disk="$(detect_free_disk_mib "${dir_to_check}" || true)"

    if [[ "${host_ram}" =~ ^[0-9]+$ && "${host_ram}" -lt "${floor_ram}" ]]; then
        constrained="yes"
    fi # end RAM threshold check
    if [[ "${host_disk}" =~ ^[0-9]+$ && "${host_disk}" -lt "${floor_disk}" ]]; then
        constrained="yes"
    fi # end disk threshold check

    if [[ "${constrained}" == "yes" ]]; then
        log_warn "host resources below source-compile recommendation (RAM=${host_ram:-?}MiB/${floor_ram}MiB, Disk=${host_disk:-?}MiB/${floor_disk}MiB)"
        return 0 # constrained host
    fi # end constrained report
    return 1 # sufficient host resources
} # end host_below_build_thresholds

fetch_and_install_prebuilt() {
    if ! has_bin curl || ! has_bin tar; then
        log_warn "curl and tar are both required for prebuilt binary installation"
        return 1 # missing curl or tar
    fi # end curl/tar check

    local platform_slug
    platform_slug="$(resolve_prebuilt_target || true)"
    if [[ -z "${platform_slug}" ]]; then
        log_warn "no prebuilt release archive published for $(uname -s)/$(uname -m)"
        return 1 # unsupported prebuilt target
    fi # end slug check

    local asset_base="https://github.com/openprx/prx/releases/latest/download/prx-${platform_slug}.tar.gz"
    local scratch_dir
    scratch_dir="$(mktemp -d -t prx-release-dl.XXXXXX)"
    local tarball_file="${scratch_dir}/prx-${platform_slug}.tar.gz"
    local digest_file="${tarball_file}.sha256"

    log_step "downloading latest prebuilt archive (${platform_slug})"
    if ! curl -fsSL "${asset_base}" -o "${tarball_file}"; then
        log_warn "failed to download ${asset_base}"
        rm -rf "${scratch_dir}"
        return 1 # archive download failed
    fi # end archive download

    if ! curl -fsSL "${asset_base}.sha256" -o "${digest_file}"; then
        log_warn "failed to download SHA-256 sidecar ${asset_base}.sha256"
        rm -rf "${scratch_dir}"
        return 1 # sidecar download failed
    fi # end sidecar download

    if ! check_sidecar_digest "${tarball_file}" "${digest_file}"; then
        rm -rf "${scratch_dir}"
        return 1 # digest verification failed
    fi # end integrity check

    if ! tar -xzf "${tarball_file}" -C "${scratch_dir}"; then
        log_warn "archive extraction failed for ${tarball_file}"
        rm -rf "${scratch_dir}"
        return 1 # tar extraction failed
    fi # end extraction

    local unpacked_bin="${scratch_dir}/prx"
    if [[ ! -x "${unpacked_bin}" ]]; then
        unpacked_bin="$(find "${scratch_dir}" -maxdepth 2 -type f -name prx -perm -u+x | head -n 1 || true)"
    fi # end binary search
    if [[ -z "${unpacked_bin}" || ! -x "${unpacked_bin}" ]]; then
        log_warn "downloaded release archive did not contain an executable prx binary"
        rm -rf "${scratch_dir}"
        return 1 # missing executable
    fi # end executable check

    local dest_bin_dir="${HOME}/.cargo/bin"
    mkdir -p "${dest_bin_dir}"
    install -m 0755 "${unpacked_bin}" "${dest_bin_dir}/prx"
    rm -rf "${scratch_dir}"

    log_step "installed verified prebuilt binary at ${dest_bin_dir}/prx"
    if [[ ":${PATH}:" != *":${dest_bin_dir}:"* ]]; then
        log_warn "${dest_bin_dir} is not on PATH; add: export PATH=\"${dest_bin_dir}:\$PATH\""
    fi # end PATH hint
    return 0 # prebuilt installed
} # end fetch_and_install_prebuilt

exec_as_root() {
    local caller_uid
    caller_uid="$(id -u)"
    if [[ "${caller_uid}" -eq 0 ]]; then
        command "$@"
    elif has_bin sudo; then # elevate via sudo
        command sudo "$@"
    else # cannot elevate
        log_err "root privileges or sudo required to install OS packages"
        return 1 # elevation unavailable
    fi # end privilege check
} # end exec_as_root

running_in_container() {
    [[ -f /.dockerenv || -f /run/.containerenv ]] && return 0 # container marker file
    [[ -r /proc/1/cgroup ]] && grep -Eq '(docker|containerd|kubepods|podman|lxc)' /proc/1/cgroup && return 0 # container cgroup
    return 1 # host environment
} # end running_in_container

pacman_safe_exec() {
    if ! running_in_container; then
        exec_as_root pacman "$@"
        return "$?" # propagate pacman exit
    fi # end bare-metal pacman path
    local tmp_pac_conf rc=0
    tmp_pac_conf="$(mktemp -t prx-pacman-conf.XXXXXX)"
    cp /etc/pacman.conf "${tmp_pac_conf}"
    if ! grep -Eq '^[[:space:]]*DisableSandboxSyscalls([[:space:]]|$)' "${tmp_pac_conf}"; then
        printf '\nDisableSandboxSyscalls\n' >>"${tmp_pac_conf}"
    fi # end container sandbox workaround
    exec_as_root pacman --config "${tmp_pac_conf}" "$@" || rc=$?
    rm -f "${tmp_pac_conf}"
    return "${rc}"
} # end pacman_safe_exec

ALPINE_BUILD_DEPS=(bash build-base pkgconf git curl openssl-dev perl ca-certificates)
MISSING_APK_LIST=()

probe_alpine_missing() {
    MISSING_APK_LIST=()
    has_bin apk || return 0
    local dep_name
    for dep_name in "${ALPINE_BUILD_DEPS[@]}"; do
        if ! apk info -e "${dep_name}" >/dev/null 2>&1; then
            MISSING_APK_LIST+=("${dep_name}")
        fi # end apk check
    done # end alpine package loop
} # end probe_alpine_missing

install_os_packages() {
    log_step "installing native build prerequisites"
    local sys_os
    sys_os="$(uname -s)"
    case "${sys_os}" in
        Linux) # Linux package managers
            if has_bin apk; then
                probe_alpine_missing
                if [[ "${#MISSING_APK_LIST[@]}" -gt 0 ]]; then
                    exec_as_root apk add --no-cache "${MISSING_APK_LIST[@]}"
                else # already present
                    log_step "all Alpine build packages already present"
                fi # end alpine install
            elif has_bin apt-get; then # Debian / Ubuntu
                exec_as_root apt-get update -qq
                exec_as_root apt-get install -y build-essential pkg-config git curl ca-certificates
            elif has_bin dnf; then # Fedora / RHEL
                exec_as_root dnf install -y gcc gcc-c++ make pkgconf-pkg-config git curl openssl-devel perl
            elif has_bin pacman; then # Arch Linux
                pacman_safe_exec -Sy --noconfirm
                pacman_safe_exec -S --noconfirm --needed gcc make pkgconf git curl openssl perl ca-certificates
            else # unknown distro
                log_warn "unrecognized package manager; ensure C/C++ toolchain, pkg-config, git, curl, OpenSSL headers, and perl exist"
            fi # end distro switch
            ;;
        Darwin) # macOS Command Line Tools
            if ! xcode-select --print-path >/dev/null 2>&1; then
                log_step "requesting Xcode Command Line Tools installation"
                xcode-select --install 2>/dev/null || true
                printf 'Complete the macOS Command Line Tools prompt, then re-run ./scripts/bootstrap.sh.\n'
                exit 0 # wait for CLT GUI
            fi # end xcode-select check
            ;;
        *) # other operating systems
            log_warn "automatic OS dependency setup not supported on ${sys_os}"
            ;;
    esac # end OS package installer
} # end install_os_packages

ensure_rustup_installed() {
    if has_bin cargo && has_bin rustc; then
        log_step "using existing Rust toolchain: $(rustc --version)"
        return 0 # rust already installed
    fi # end existing rust check
    if ! has_bin curl; then
        log_err "curl is required to bootstrap rustup"
        exit 1 # missing curl
    fi # end curl check

    log_step "bootstrapping Rust toolchain via rustup-init"
    local host_triple=""
    case "$(uname -s)/$(uname -m)" in
        Linux/x86_64) host_triple="x86_64-unknown-linux-gnu" ;;
        Linux/aarch64|Linux/arm64) host_triple="aarch64-unknown-linux-gnu" ;;
        Darwin/x86_64) host_triple="x86_64-apple-darwin" ;;
        Darwin/arm64|Darwin/aarch64) host_triple="aarch64-apple-darwin" ;;
    esac # end rustup triple resolution

    if [[ -n "${host_triple}" ]]; then
        local init_bin init_sha bin_url
        init_bin="$(mktemp -t prx-rustup-bin.XXXXXX)"
        init_sha="$(mktemp -t prx-rustup-sha.XXXXXX)"
        bin_url="https://static.rust-lang.org/rustup/dist/${host_triple}/rustup-init"
        if ! curl --proto '=https' --tlsv1.2 -sSf "${bin_url}" -o "${init_bin}"; then
            rm -f "${init_bin}" "${init_sha}"
            log_err "unable to download ${bin_url}"
            exit 1 # rustup download failed
        fi # end rustup-init download
        if curl --proto '=https' --tlsv1.2 -sSf "${bin_url}.sha256" -o "${init_sha}" 2>/dev/null; then
            if ! check_sidecar_digest "${init_bin}" "${init_sha}"; then
                rm -f "${init_bin}" "${init_sha}"
                exit 1 # rustup digest mismatch
            fi # end rustup digest check
        else # sidecar unreachable
            log_warn "rustup-init .sha256 sidecar unreachable; proceeding over pinned TLS 1.2+"
        fi # end sidecar fetch
        chmod +x "${init_bin}"
        "${init_bin}" -y
        rm -f "${init_bin}" "${init_sha}"
    else # fallback platform
        curl -sSf --tlsv1.2 --proto '=https' https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
    fi # end rustup execution

    if [[ -f "${HOME}/.cargo/env" ]]; then
        # shellcheck disable=SC1091
        . "${HOME}/.cargo/env"
    fi # end source cargo env

    if ! has_bin cargo; then
        log_err "cargo still missing from PATH after rustup; run: . \"${HOME}/.cargo/env\""
        exit 1 # cargo missing from PATH
    fi # end post-install cargo check
} # end ensure_rustup_installed

ask_yes_no() {
    local prompt_text="$1"
    local fallback="$2"
    local hint="[y/N]"
    [[ "${fallback}" == "yes" ]] && hint="[Y/n]"
    local reply=""
    while :; do # interactive prompt loop
        if ! read -r -p "${prompt_text} ${hint} " reply; then
            log_err "interactive input closed unexpectedly"
            exit 1 # EOF on stdin
        fi # end read check
        reply="${reply:-${fallback}}"
        case "$(printf '%s' "${reply}" | tr '[:upper:]' '[:lower:]')" in
            y|yes) return 0 ;;
            n|no) return 1 ;;
            *) printf 'Enter yes or no.\n' ;;
        esac # end answer parse
    done # end prompt loop
} # end ask_yes_no

collect_guided_choices() {
    local kernel="$1"
    printf '\nOpenPRX Interactive Bootstrap Wizard\n\n'
    local dep_default="no"
    [[ "${kernel}" == "Linux" ]] && dep_default="yes"
    if ask_yes_no "Install native OS build packages (${kernel})?" "${dep_default}"; then
        opt_sys_deps="true"
    fi # end sys deps question

    if ! (has_bin cargo && has_bin rustc); then
        if ask_yes_no "Rust toolchain missing; install via rustup?" "yes"; then
            opt_install_rust="true"
        fi # end rust question
    fi # end rust presence check

    if ask_yes_no "Execute release build before cargo install?" "yes"; then
        opt_skip_build="false"
    else # skip separate build
        opt_skip_build="true"
    fi # end build-first question

    if ask_yes_no "Install prx executable into ~/.cargo/bin?" "yes"; then
        opt_skip_install="false"
    else # skip cargo install
        opt_skip_install="true"
    fi # end install question

    if ask_yes_no "Run prx init after installation?" "no"; then
        opt_run_init="true"
        if ask_yes_no "Use interactive initialization wizard?" "yes"; then
            opt_interactive_init="true"
        else # quick non-interactive init
            opt_interactive_init="false"
            local entered_provider="" entered_model="" entered_key=""
            read -r -p "Provider [${cfg_provider}]: " entered_provider || exit 1
            [[ -n "${entered_provider}" ]] && cfg_provider="${entered_provider}"
            read -r -p "Model [${cfg_model:-optional}]: " entered_model || exit 1
            [[ -n "${entered_model}" ]] && cfg_model="${entered_model}"
            if [[ -z "${cfg_api_key}" ]]; then
                read -r -s -p "API key (blank switches to interactive init): " entered_key || exit 1
                printf '\n'
                if [[ -n "${entered_key}" ]]; then
                    cfg_api_key="${entered_key}"
                else # fallback to interactive
                    opt_interactive_init="true"
                fi # end key check
            fi # end missing key prompt
        fi # end init style choice
    fi # end init question

    if ! ask_yes_no "Execute OpenPRX bootstrap with these settings?" "yes"; then
        log_step "aborted by operator"
        exit 0 # operator declined
    fi # end confirmation
} # end collect_guided_choices

launch_docker_flow() {
    if ! has_bin docker || ! docker info >/dev/null 2>&1; then
        log_err "Docker CLI and a running Docker daemon are required for --docker"
        exit 1 # docker unavailable
    fi # end docker readiness check

    local img_tag="${PRX_DOCKER_IMAGE:-prx-bootstrap:local}"
    local base_persist="${checkout_dir}/.openprx-docker"
    [[ "${is_ephemeral_clone}" == "true" ]] && base_persist="${HOME}/.openprx-docker"
    local persist_root="${PRX_DOCKER_DATA_DIR:-${base_persist}}"
    mkdir -p "${persist_root}/.openprx" "${persist_root}/workspace"

    if [[ "${opt_skip_build}" == "false" ]]; then
        log_step "building OpenPRX container image (${img_tag})"
        docker build --target release -t "${img_tag}" "${checkout_dir}"
    fi # end image build

    local container_args=()
    if [[ "${opt_interactive_init}" == "true" ]]; then
        container_args=(init --interactive)
    else # env-based container init
        if [[ -z "${cfg_api_key}" ]]; then
            log_err "--docker non-interactive initialization requires --api-key or PRX_API_KEY (or pass --interactive-init)"
            exit 1 # missing docker api key
        fi # end docker key check
        container_args=(init --from-env PRX_INIT_API_KEY --provider "${cfg_provider}")
        [[ -n "${cfg_model}" ]] && container_args+=(--model "${cfg_model}")
    fi # end container init command construction

    local host_ug
    host_ug="$(id -u):$(id -g)"
    PRX_INIT_API_KEY="${cfg_api_key}" docker run --rm -it \
        -e PRX_INIT_API_KEY \
        --user "${host_ug}" \
        -e HOME=/prx-data \
        -e PRX_WORKSPACE=/prx-data/workspace \
        -v "${persist_root}/.openprx:/prx-data/.openprx" \
        -v "${persist_root}/workspace:/prx-data/workspace" \
        "${img_tag}" \
        "${container_args[@]}"

    log_step "container bootstrap finished; state persisted at ${persist_root}"
} # end launch_docker_flow

self_script="${BASH_SOURCE[0]:-$0}"
scripts_folder="$(cd "$(dirname "${self_script}")" >/dev/null 2>&1 && pwd || pwd)"
default_root="$(cd "${scripts_folder}/.." >/dev/null 2>&1 && pwd || pwd)"
git_origin_url="https://github.com/openprx/prx.git"
argc_initial="$#"

wizard_policy="auto"
opt_docker="false"
opt_sys_deps="false"
opt_install_rust="false"
opt_prefer_prebuilt="false"
opt_prebuilt_only="false"
opt_force_source="false"
opt_run_init="false"
opt_interactive_init="false"
opt_skip_build="false"
opt_skip_install="false"
did_prebuilt="false"

cfg_api_key="${PRX_API_KEY:-}"
cfg_provider="${PRX_PROVIDER:-openrouter}"
cfg_model="${PRX_MODEL:-}"

while [[ "$#" -gt 0 ]]; do
    cur_flag="$1"
    case "${cur_flag}" in
        --guided) wizard_policy="on"; shift ;;
        --no-guided) wizard_policy="off"; shift ;;
        --docker) opt_docker="true"; shift ;;
        --install-system-deps) opt_sys_deps="true"; shift ;;
        --install-rust) opt_install_rust="true"; shift ;;
        --prefer-prebuilt) opt_prefer_prebuilt="true"; shift ;;
        --prebuilt-only) opt_prebuilt_only="true"; shift ;;
        --force-source-build) opt_force_source="true"; shift ;;
        --init) opt_run_init="true"; shift ;;
        --interactive-init) opt_run_init="true"; opt_interactive_init="true"; shift ;;
        --api-key) # API key value
            cfg_api_key="${2:-}"
            [[ -n "${cfg_api_key}" ]] || { log_err "--api-key expects a non-empty value"; exit 1; }
            shift 2 # consume key pair
            ;;
        --provider) # provider identifier
            cfg_provider="${2:-}"
            [[ -n "${cfg_provider}" ]] || { log_err "--provider expects a non-empty value"; exit 1; }
            shift 2 # consume provider pair
            ;;
        --model) # model identifier
            cfg_model="${2:-}"
            [[ -n "${cfg_model}" ]] || { log_err "--model expects a non-empty value"; exit 1; }
            shift 2 # consume model pair
            ;;
        --build-first) opt_skip_build="false"; shift ;;
        --skip-build) opt_skip_build="true"; shift ;;
        --skip-install) opt_skip_install="true"; shift ;;
        -h|--help) show_help; exit 0 ;;
        *) # unknown option
            log_err "unrecognized flag: ${cur_flag}"
            show_help
            exit 1 # bad cli option
            ;;
    esac # end CLI option switch
done # end CLI parsing loop

host_kernel="$(uname -s)"
if [[ "${wizard_policy}" == "auto" ]]; then
    if [[ "${host_kernel}" == "Linux" && "${argc_initial}" -eq 0 && -t 0 && -t 1 ]]; then
        wizard_policy="on"
    else # non-interactive default
        wizard_policy="off"
    fi # end auto wizard check
fi # end auto policy resolution

if [[ "${opt_docker}" == "true" && "${wizard_policy}" == "on" ]]; then
    log_warn "--guided is disabled when --docker is active"
    wizard_policy="off"
fi # end docker+guided conflict check

[[ "${wizard_policy}" == "on" ]] && collect_guided_choices "${host_kernel}"

if [[ "${opt_docker}" == "false" ]]; then
    if [[ "${host_kernel}" == "Linux" && -z "${PRX_DISABLE_ALPINE_AUTO_DEPS:-}" ]] && has_bin apk; then
        probe_alpine_missing
        if [[ "${#MISSING_APK_LIST[@]}" -gt 0 && "${opt_sys_deps}" == "false" ]]; then
            log_step "Alpine missing build packages (${MISSING_APK_LIST[*]}); enabling system package setup"
            opt_sys_deps="true"
        fi # end alpine auto-enable
    fi # end alpine probe
    [[ "${opt_sys_deps}" == "true" ]] && install_os_packages
    [[ "${opt_install_rust}" == "true" ]] && ensure_rustup_installed
fi # end host prerequisite setup

checkout_dir="${default_root}"
is_ephemeral_clone="false"
ephemeral_dir=""
trap '[[ "${is_ephemeral_clone}" == "true" && -n "${ephemeral_dir}" && -d "${ephemeral_dir}" ]] && rm -rf "${ephemeral_dir}"' EXIT

if [[ ! -f "${checkout_dir}/Cargo.toml" ]]; then
    if [[ -f "${PWD}/Cargo.toml" ]]; then
        checkout_dir="${PWD}"
    else # clone shallow checkout
        has_bin git || { log_err "git is required when running outside an OpenPRX repository"; exit 1; }
        ephemeral_dir="$(mktemp -d -t prx-src-clone.XXXXXX)"
        log_step "cloning ${git_origin_url} into temporary workspace"
        git clone --depth 1 "${git_origin_url}" "${ephemeral_dir}"
        checkout_dir="${ephemeral_dir}"
        is_ephemeral_clone="true"
    fi # end working checkout discovery
fi # end Cargo.toml check

cd "${checkout_dir}"
log_step "workspace root: ${checkout_dir}"

if [[ "${opt_force_source}" == "true" ]]; then
    opt_prefer_prebuilt="false"
    opt_prebuilt_only="false"
elif [[ "${opt_prebuilt_only}" == "true" ]]; then # prebuilt-only implies prefer-prebuilt
    opt_prefer_prebuilt="true"
fi # end source/prebuilt precedence

if [[ "${opt_docker}" == "true" ]]; then
    if [[ "${opt_run_init}" == "false" ]]; then
        opt_run_init="true"
        [[ -z "${cfg_api_key}" ]] && opt_interactive_init="true"
    fi # end default docker init
    launch_docker_flow
    exit 0 # docker flow complete
fi # end docker mode dispatch

if [[ "${opt_force_source}" == "false" ]]; then
    if [[ "${opt_prefer_prebuilt}" == "false" ]] && host_below_build_thresholds "${checkout_dir}"; then
        opt_prefer_prebuilt="true"
    fi # end low-resource prebuilt fallback
    if [[ "${opt_prefer_prebuilt}" == "true" ]]; then
        if fetch_and_install_prebuilt; then
            did_prebuilt="true"
            opt_skip_build="true"
            opt_skip_install="true"
        elif [[ "${opt_prebuilt_only}" == "true" ]]; then # prebuilt required
            log_err "--prebuilt-only requested and prebuilt installation did not succeed"
            exit 1 # prebuilt required
        else # fallback to cargo compile
            log_warn "falling back to local Cargo compilation"
        fi # end prebuilt attempt
    fi # end prefer_prebuilt block
fi # end non-forced-source block

if [[ "${did_prebuilt}" == "false" && ( "${opt_skip_build}" == "false" || "${opt_skip_install}" == "false" ) ]]; then
    if ! has_bin cargo; then
        log_err "cargo not found; install Rust via https://rustup.rs or re-run with --install-rust"
        exit 1 # missing cargo
    fi # end cargo requirement check
fi # end source build precheck

if [[ "${opt_skip_build}" == "false" ]]; then
    log_step "compiling release binary (cargo build --locked --release)"
    cargo build --locked --release
fi # end cargo build

if [[ "${opt_skip_install}" == "false" ]]; then
    log_step "installing prx binary via cargo install --locked"
    cargo install --path "${checkout_dir}" --force --locked
fi # end cargo install

if [[ "${opt_run_init}" == "true" ]]; then
    resolved_prx=""
    if has_bin prx; then
        resolved_prx="prx"
    elif [[ -x "${HOME}/.cargo/bin/prx" ]]; then # cargo bin path
        resolved_prx="${HOME}/.cargo/bin/prx"
    elif [[ -x "${checkout_dir}/target/release/prx" ]]; then # target release path
        resolved_prx="${checkout_dir}/target/release/prx"
    else # binary unavailable
        log_err "unable to locate installed prx binary for --init"
        exit 1 # prx binary missing
    fi # end binary lookup

    if [[ "${opt_interactive_init}" == "true" ]]; then
        "${resolved_prx}" init --interactive
    else # non-interactive init
        if [[ -z "${cfg_api_key}" ]]; then
            log_err "--init requires --api-key / PRX_API_KEY, or use --interactive-init"
            exit 1 # missing init api key
        fi # end api key check
        init_argv=("${resolved_prx}" init --from-env PRX_INIT_API_KEY --provider "${cfg_provider}")
        [[ -n "${cfg_model}" ]] && init_argv+=(--model "${cfg_model}")
        PRX_INIT_API_KEY="${cfg_api_key}" "${init_argv[@]}"
    fi # end host init execution
fi # end opt_run_init

log_step "OpenPRX bootstrap complete (try: prx status | prx chat | prx gateway)"
