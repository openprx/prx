#!/usr/bin/env bash
# QA host only. Thin wrapper: environment for rootless podman, then run_bench.py
# under the venv that has Harbor. See README.md for the options.
set -euo pipefail
unset PRX_BENCH_API_KEY
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd "$script_dir/../../.."
export DOCKER_HOST=${DOCKER_HOST:-unix:///run/user/$(id -u)/podman/podman.sock}
export PODMAN_COMPOSE_PROVIDER=/opt/ops/bench/bin/docker-compose
export PODMAN_COMPOSE_WARNING_LOGS=false
export PYTHONPATH="$PWD/scripts/bench/harbor${PYTHONPATH:+:$PYTHONPATH}"
python=${BENCH_PYTHON:-/opt/ops/bench/venv/bin/python}
exec "$python" "$script_dir/run_bench.py" "$@"
