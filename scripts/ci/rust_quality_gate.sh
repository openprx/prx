#!/bin/bash
# OpenPRX Rust formatting and Clippy verification runner.
set -o errexit -o nounset -o pipefail

lint_level="correctness"
if [[ "${1:-}" == "--strict" ]]; then
    lint_level="strict"
fi # end argument check

printf '[prx-rust-gate] checking formatting via cargo fmt\n'
cargo fmt --check --all

if [[ "${lint_level}" == "strict" ]]; then
    printf '[prx-rust-gate] running strict workspace clippy (-D warnings)\n'
    cargo clippy --all-targets --locked -- -D warnings
else # correctness mode
    printf '[prx-rust-gate] running correctness clippy (-D clippy::correctness)\n'
    cargo clippy --all-targets --locked -- -D clippy::correctness
fi # end clippy dispatch
