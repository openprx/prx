# PRX Terminal-Bench adapter (Harbor)

Runs the PRX binary as a Harbor installed agent on Terminal-Bench tasks, in
parallel and resumable, and records a trajectory per trial.

## What is pinned, and where

`pins.py` is the only place: dataset `terminal-bench/terminal-bench@4.1.0`, its
digest (`DATASET_DIGEST`, the value `--print-digest` prints for the exported
dataset), the Harbor version
(`HARBOR_VERSION`), trials per task (5, the rules' minimum) and the default
concurrency (2). A real run refuses a Harbor of another version, refuses to start when the
dataset's printed digest differs from the pin (both values are printed), and
refuses an empty pin unless `--allow-unpinned` is given. To change the pin:
export the dataset once, run `run_tb2.sh --profile mock --run-id x
--print-digest`, check it against the submission CI, and write it into
`pins.py`.

## Prerequisites (QA host)

- Harbor in `/opt/ops/bench/venv`, rootless podman with its socket and compose
  v2 (paths are set in `run_tb2.sh`; override the interpreter with `BENCH_PYTHON`).
- A PRX binary and its `<binary>.sha256` file (`build_musl.sh` builds a static
  one). The `mock` profile needs a binary built with the `test-mock` feature.
- For key-proxy profiles: a 0600 key file under `/opt/ops/bench/secrets/`.
- Python 3.11 or newer (`tomllib`).

## Profiles (`profiles/`)

A profile names the provider and model and the context window; it holds no
secret. Replace every PLACEHOLDER before a real run.

| Profile | Provider / model | Credential |
|---|---|---|
| `mock` | `mock` / `mock` | none; dry runs of the plumbing without a model |
| `kimi` | `kimi-code` / `kimi-for-coding` | key file on the host behind the per-trial key proxy; the container gets a throwaway token |
| `openai-codex` | `openai-codex` / `gpt-5.2-codex` | the operator must have run `prx auth login --provider openai-codex` beforehand; the adapter never logs in. The store files named in `auth_files` are uploaded 0600 into the trial's private config directory and removed after it |

Profile keys: `provider`, `model`, `native_tools` (pass `--native-tools` at init
for model ids outside the release catalog), `context_window` (written to
`[agent.compaction] max_context_tokens`), `proxy` (`key` or `none`), optional
`temperature` (unset means no `-t` argument is sent), optional `model_settings`
table (copied to `[model_settings."<provider>/<model>"]`, for example a
reasoning level), `prices`, and for login providers `auth_source_dir` and
`auth_files`. Compaction stays enabled and retries stay at PRX defaults; there
is no benchmark-specific prompt.

Credentials reach PRX only as the environment of one `prx init --from-env
PRX_BENCH_CRED` exec inside the container (the per-trial proxy token, never the
provider key). Nothing secret is written by the adapter, and the rest of the
profile is a credential-free `config.d/cost.toml` fragment. The fragment must use a
managed fragment name (`SPLIT_FILE_LAYOUT` in `src/config/files.rs`): PRX skips any other
`config.d` file, which would silently drop the whole profile, `api_url` included. Before
`prx init` the adapter maps the proxy host name (`host.containers.internal`) to the proxy's
bind address in the task container's `/etc/hosts` when the runtime (Docker) does not resolve
it, fails the trial early if it cannot, and records the host setup in
`agent/prx-adapter-notes.txt`.

The key proxy forwards only `POST /chat/completions`, which is all Kimi Code
needs, so it is unchanged; `openai-codex` (Responses API, OAuth) bypasses it.

## Running

Options of `run_tb2.sh` (it passes everything to `run_bench.py`):
`--profile`, `--run-id`, `--binary`, `--git-sha`, `--key-file`, `--runs-dir`,
`--dataset-dir`, `--trials` (default 5), `--concurrency` (default 2),
`--subset N`, `--tasks a,b`, `--agent-timeout-multiplier`,
`--verifier-timeout-multiplier` (Harbor's verifier timeout multiplier, default 1),
`--task-wall-limit-sec` (stop a single trial after N seconds, remove its
containers, and mark `outcome: timeout-wall`), `--job-wall-limit-sec` (stop the
active trial when total job elapsed time reaches M seconds, mark remaining units
`not-run: job-limit`, and exit with code 3), `--disk-stop-gib` (before starting
a unit, if free space on `--image-store` is below N GiB, mark remaining units
`not-run: disk-limit` and exit with code 4), `--load-max` (before starting a
unit, poll every 30 s up to 600 s while the 1-minute load average exceeds this
value), `--proxy-bind`, `--proxy-peers`, `--allow-github`, `--allow-unpinned`,
`--image-store` (default `/data`), `--container-cli` (default `podman`),
`--oracle`, `--dry-run`.

Environment overrides for `run_bench.py`: `BENCH_HARBOR` (Harbor CLI path;
defaults to `harbor` next to the active Python interpreter or on `PATH`),
`BENCH_ROOT` (base directory for default `--dataset-dir` / `--runs-dir`,
default `./.bench`), `BENCH_DATASETS_DIR`, and `BENCH_RUNS_DIR`.

```
# (a) mock dry run: prints the plan, starts nothing
scripts/bench/harbor/run_tb2.sh --profile mock --run-id dry1 --subset 2 --dry-run

# (b) 5-task subset on Kimi, 1 trial
scripts/bench/harbor/run_tb2.sh --profile kimi --run-id kimi-sub1 --subset 5 --trials 1 \
  --binary /opt/ops/bench/bin/prx --git-sha <sha> --key-file /opt/ops/bench/secrets/kimi \
  --allow-unpinned

# (c) full run
scripts/bench/harbor/run_tb2.sh --profile kimi --run-id kimi-full1 \
  --binary /opt/ops/bench/bin/prx --git-sha <sha> --key-file /opt/ops/bench/secrets/kimi --concurrency 4

# (d) resume: the same command with the same --run-id
```

The unit of work is one trial = one Harbor job (`-n 1`), so concurrency,
failure isolation and resume work per trial. A failed, timed-out or crashing
trial is recorded and the run goes on. A rerun skips every trial whose marker
`results/<task>__t<n>.json` says `done` and retries the others. Before launching
a retry, any stale `jobs/<run-id>__<task>__t<n>` directory from a prior non-done
attempt is moved aside (`<job>__prev-<UTC-timestamp>`) so Harbor starts a fresh
job rather than reusing stale state.

Marker `status` values: `done` (the agent ran and Harbor's `result.json` holds a verifier
reward), `error` (environment start failure, an exception, or no verifier result; `error_class`
carries Harbor's exception type or `no_verifier_result` / `no_result_json` / `no_trial_dir` /
`agent_did_not_run`), `timeout` (the per-task limit, agent timeout plus 30 minutes, expired) and
`failed` (Harbor exited non-zero, or finalize/scan failed). The marker also records `reward` and
`verdict` (`pass` for reward 1.0, else `fail`); `done` is not a pass signal by itself. The field
names read from `result.json` (`verifier_result.rewards.reward`, `exception_info.exception_type`,
`agent_execution`) are the ones `record.py` already uses; they are unverified against a live
trial directory and are parsed defensively.

The per-task limit stops the whole process group of `harbor run` (it is started in its own
session): SIGINT first, SIGKILL after 3 minutes, and a final SIGKILL for stragglers.

## Oracle run

`--oracle` runs Harbor's built-in oracle agent (the reference solutions) through the same
per-trial path, disk guard and markers. It needs no profile, PRX binary, git sha or key, and no
PRX finalize step runs. Example:

```
scripts/bench/harbor/run_tb2.sh --oracle --run-id oracle1 --trials 1 --allow-unpinned
```

The agent name passed to Harbor is `oracle` (`ORACLE_AGENT` in `run_bench.py`). It is not
confirmed offline: confirm on the host with `harbor run --help` (agent names) before relying on
it, and change `ORACLE_AGENT` if Harbor names it differently.

## Known host issue

Rootless podman can fail to unpack an image layer with
`lchown ...: invalid argument` (seen on `atrx-vep-crispr`). The cause is a user-namespace
mapping too small for the file owners in the layer: check that `/etc/subuid` and `/etc/subgid`
give the benchmark user a range of at least 65536 ids (then `podman system migrate`). Check it on
the host; the harness does not work around it and records the trial as `error`.

## Disk guard (per-task prune and pause)

Trials run task-major (all trials of a task, then the next). The first trial of
a task waits while free space is below 4 GiB on the image store (`--image-store`,
default `/data`) or on `/`, logging `pausing: free disk X GB < 4 GB on <path>`
once a minute; it never skips or fails a task for disk reasons, and the operator
stops the run to stop the wait. After the task's last trial (any outcome) the
harness removes only the images that appeared while the task ran and the
task's own containers, and logs what it removed. The images are found by ID: the
harness records every local image ID (`podman images -a`) before the task's first
trial and diffs it afterwards, because Harbor's images end up untagged (`<none>`)
and a reference match frees nothing. The task's containers (names starting with the
task name) are removed first (`podman rm -f`), then each new image ID (`podman rmi`).
An image that existed before the task is never touched, and a new image still used
by a container of another task is kept. If the image listing fails, nothing is removed. Per task it writes `results/<task>__images.json`: image sizes,
the new image IDs with sizes, bytes pulled, free bytes per path before the
task, after its trials and after the prune, the removed images and containers,
and the bytes freed. Use these to size the next run (image sizes are not known
in advance). `--dry-run` prints the digest check, the current free space and the
what each task would remove, without containers or waiting.

## Where results land

`/opt/ops/bench/runs/<run-id>/` (`--runs-dir`):

- `run.json`: dataset, digest, Harbor version, profile, binary hash, blocked hosts.
- `results/<task>__t<n>.json`: per-trial status marker.
- `results/<task>__images.json`: per-task image sizes, disk free before/after, prune log.
- `jobs/<run-id>__<task>__t<n>/<trial>/`: Harbor's job output. `agent/` holds the
  raw output (`prx-stdout.txt`, `prx-stderr.txt`, `costs.jsonl`,
  `prx-transcript-stderr.txt`), the step-by-step
  trajectory `agent/trajectory.json` (ATIF) and `agent/prx-trial.json` (the record).

Trajectories are masked before they are written: tokens matching
`(prx_|sk-|sk-or-|ibk_)[A-Za-z0-9_-]+` and every value of an environment variable
whose name ends in `_KEY` or `_TOKEN` (8 characters or longer).

Trajectory source: after the PRX exec ends (or is killed), the adapter runs
`prx chat --transcript last` inside the container and reads the JSON it prints
(see `docs/chat-transcript-export.md`). Each model response is an ATIF agent
step with its tool calls (`arguments` as PRX stored them, already redacted) and
`metrics` from the per-request usage PRX recorded when the response arrived;
each tool's full stored output is the observation of the call it answers;
`extra.tool_results` keeps status, size and `output_truncated`, and
`extra.fidelity` is `transcript_export` with each run's status (`interrupted`
for a killed turn). The text a model wrote next to its tool calls is not stored
by PRX and is not in the trajectory. If the export fails (an older binary) the
trajectory falls back to the saved chat session (`chat --save`: tool names,
argument previews and success flags, no outputs) or, without one, to the final
answer, and `extra.note` says so.

Usage of a killed trial: the turn settles nothing, so `costs.jsonl` is empty.
The record then takes the token counts from the export's totals
(`usage.source: transcript_export`, `cost_usd` unavailable as
`killed_before_settlement`). Reasoning tokens are not recorded by PRX.

Cleanup reserve: the PRX exec gets the agent timeout minus 60 seconds; the
reserve covers the kill (10 s), the config scan (15 s), collection including
the transcript export (30 s) and removal of the private directory (5 s).

## Network block and its limits

The task containers get `0.0.0.0` / `::` entries in `/etc/hosts` for `tbench.ai`,
`www.tbench.ai`, `github.com`, `www.github.com`, `raw.githubusercontent.com` and
`codeload.github.com` (`--allow-github` leaves the GitHub names out, which makes
the benchmark repositories reachable). Limits: it is a name block, not a network
filter. It does not stop a literal IP address, another DNS name or mirror, a
proxy, or an agent that edits `/etc/hosts` (it runs as root in the container). A
hostname cannot name one repository, so all of GitHub is blocked; tasks that
need GitHub downloads fail while it is on. Real egress filtering needs root on
the host (nftables or a podman network with a firewall) and is not done here.
Review trajectories for access attempts before any upload.

## Submission checklist (from the leaderboard rules)

- All tasks of the pinned dataset, at least 5 trials each, no task overrides.
- Default timeouts and resources (`--agent-timeout-multiplier 1`).
- The agent cannot reach the benchmark website or repository (see above).
- ATIF trajectories for all passing trials; review them for secrets and site access.
- Oracle agent run 5 times on the dataset under podman before the PRX run.
- Public Hub upload (`harbor upload` on the job directories) and the validation
  scripts (`lb filter` and the static checks) clean.
- Community submissions to the official board are closed at the time of writing;
  label a self-run result as unofficial.
