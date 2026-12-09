"""Terminal-Bench runner: parallel, resumable, one Harbor job per (task, trial).

Runs under a Python 3.11+ interpreter with Harbor available (override the Harbor
binary with BENCH_HARBOR). `--dry-run` prints the plan and needs neither Harbor
nor podman.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import tomllib

import pins
from profile import load_profile, read_bounded

RUN_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
BENCH_ROOT = Path(os.environ.get("BENCH_ROOT", Path.cwd() / ".bench"))
DATASETS = Path(os.environ.get("BENCH_DATASETS_DIR", BENCH_ROOT / "datasets"))
RUNS = Path(os.environ.get("BENCH_RUNS_DIR", BENCH_ROOT / "runs"))
ORACLE_AGENT = "oracle"
JOB_LIMIT_EXIT = 3  # exit code when --job-wall-limit-sec ends the job
DISK_LIMIT_EXIT = 4  # exit code when --disk-stop-gib stops the job
LOAD_WAIT_SEC = 600  # --load-max: longest wait before a task starts


def resolve_harbor():
    """Return the Harbor CLI path from BENCH_HARBOR, sibling of sys.executable, or PATH."""
    env = os.environ.get("BENCH_HARBOR")
    if env:
        return env
    sibling = Path(sys.executable).with_name("harbor")
    if sibling.is_file():
        return str(sibling)
    return shutil.which("harbor") or "harbor"


def build_parser():
    p = argparse.ArgumentParser(description="Run Terminal-Bench tasks with PRX (parallel, resumable).",
                                epilog="Run ids name a run directory; rerunning the same id resumes it.")
    p.add_argument("--profile", help="profile name under profiles/ or a TOML path (not used with --oracle)")
    p.add_argument("--oracle", action="store_true",
                   help="run Harbor's oracle agent (reference solutions): no PRX binary, profile or key")
    p.add_argument("--run-id", required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--git-sha")
    p.add_argument("--key-file", type=Path)
    p.add_argument("--runs-dir", type=Path, default=RUNS,
                   help="root directory for benchmark runs (default: $BENCH_RUNS_DIR or $BENCH_ROOT/runs or ./.bench/runs)")
    p.add_argument("--dataset-dir", type=Path, default=DATASETS / f"terminal-bench-{pins.DATASET_VERSION}",
                   help="directory containing exported benchmark tasks "
                        "(default: $BENCH_DATASETS_DIR/terminal-bench-<ver>)")
    p.add_argument("--trials", type=int, default=pins.TRIALS_DEFAULT)
    p.add_argument("--concurrency", type=int, default=pins.CONCURRENCY_DEFAULT)
    p.add_argument("--subset", type=int, help="evenly spaced sample of N tasks (dry runs)")
    p.add_argument("--tasks", help="comma-separated task names (overrides the dataset listing)")
    p.add_argument("--agent-timeout-multiplier", type=float, default=1)
    p.add_argument("--verifier-timeout-multiplier", type=float, default=1,
                   help="multiplier for the verifier timeout, passed to Harbor (default 1)")
    p.add_argument("--task-wall-limit-sec", type=float, default=None,
                   help="stop a task whose trial runs longer than N seconds: its harbor child, then its containers; "
                        "the marker gets outcome timeout-wall (default off)")
    p.add_argument("--job-wall-limit-sec", type=float, default=None,
                   help="when the job's elapsed time passes M seconds, stop the current task (marked timeout-wall), "
                        "mark the remaining tasks not-run: job-limit and exit with code 3 (default off)")
    p.add_argument("--disk-stop-gib", type=float, default=None,
                   help="before a task starts, if free space on the image store is under N GiB, the remaining tasks are "
                        "marked not-run: disk-limit and the script exits with code 4 (default off)")
    p.add_argument("--load-max", type=float, default=None,
                   help="before a task starts, wait (up to 600 s, polling every 30 s) while the 1-minute load average "
                        "is above this value (default off)")
    p.add_argument("--proxy-bind")
    p.add_argument("--proxy-peers")
    p.add_argument("--image-store", type=Path, default=Path(pins.IMAGE_STORE_DEFAULT),
                   help="path on the filesystem that holds the container images (disk guard)")
    p.add_argument("--container-cli", default="podman", help="CLI that lists and removes images and containers")
    p.add_argument("--allow-github", action="store_true",
                   help="do not block github.com (the benchmark repositories become reachable)")
    p.add_argument("--allow-unpinned", action="store_true", help="run although DATASET_DIGEST is empty")
    p.add_argument("--print-digest", action="store_true", help="print the dataset digest and exit")
    p.add_argument("--dry-run", action="store_true", help="print the plan; start nothing")
    return p


def check_args(p, a):
    if not RUN_ID.fullmatch(a.run_id):
        p.error("run id must be 1-64 characters of letters, digits, '.', '_' or '-'")
    if a.trials < 1 or a.concurrency < 1 or (a.subset is not None and a.subset < 1):
        p.error("trials, concurrency and subset must be positive")
    if not math.isfinite(a.agent_timeout_multiplier) or a.agent_timeout_multiplier <= 0:
        p.error("timeout multiplier must be finite and positive")
    if not math.isfinite(a.verifier_timeout_multiplier) or a.verifier_timeout_multiplier <= 0:
        p.error("verifier timeout multiplier must be finite and positive")
    for flag, value in (("--task-wall-limit-sec", a.task_wall_limit_sec), ("--job-wall-limit-sec", a.job_wall_limit_sec),
                        ("--disk-stop-gib", a.disk_stop_gib), ("--load-max", a.load_max)):
        if value is not None and (not math.isfinite(value) or value <= 0):
            p.error(f"{flag} must be finite and positive")
    if a.trials < pins.TRIALS_DEFAULT and not a.dry_run and a.subset is None and not a.tasks:
        p.error(f"a submittable run needs at least {pins.TRIALS_DEFAULT} trials")
    if not a.oracle and not a.profile:
        p.error("--profile is required (or --oracle)")
    if not (a.dry_run or a.print_digest or a.oracle) and not (a.binary and a.git_sha):
        p.error("--binary and --git-sha are required")


def list_tasks(dataset):
    return sorted(f.parent.name for f in Path(dataset).glob("*/task.toml"))


def ensure_dataset(dataset, run=subprocess.run):
    """Export the pinned dataset once; flatten the dataset-name directory Harbor adds."""
    dataset = Path(dataset)
    if not list_tasks(dataset):
        run([resolve_harbor(), "download", f"{pins.DATASET_NAME}@{pins.DATASET_VERSION}", "-o", str(dataset)],
            timeout=900, check=True)
        for nested in [d for d in dataset.iterdir() if d.is_dir() and list_tasks(d)]:
            for child in nested.iterdir():
                child.rename(dataset / child.name)
            nested.rmdir()
    if not list_tasks(dataset):
        raise ValueError("download did not produce local tasks")


def dataset_digest(dataset):
    lines = [f"{name}:{hashlib.sha256(read_bounded(Path(dataset) / name / 'task.toml')).hexdigest()}"
             for name in list_tasks(dataset)]
    return hashlib.sha256("\n".join(lines).encode()).hexdigest()


def select(names, subset=None, explicit=None):
    names = sorted(explicit.split(",")) if explicit else sorted(names)
    if any(Path(n).name != n or n in ("", ".", "..") for n in names):
        raise ValueError("task names must be dataset directory names")
    if subset is None or subset >= len(names):
        return names
    step = len(names) / subset
    return [names[int(i * step)] for i in range(subset)]


def units(tasks, trials):
    return [(task, n) for task in tasks for n in range(1, trials + 1)]


def job_name(run_id, task, n):
    return f"{run_id}__{task}__t{n}"


def marker(run_dir, task, n):
    return Path(run_dir) / "results" / f"{task}__t{n}.json"


def pending(run_dir, plan):
    """Units without a recorded finished result for this run id (a rerun skips the rest)."""
    done = []
    for task, n in plan:
        path = marker(run_dir, task, n)
        try:
            if json.loads(path.read_text()).get("status") == "done":
                continue
        except (OSError, ValueError):
            pass
        done.append((task, n))
    return done


def harbor_command(a, task_dir, name, seconds, digest, block_hosts):
    harbor = resolve_harbor()
    if getattr(a, "oracle", False):
        # The agent name is passed through the same command path; confirm it on the host with `harbor run --help`.
        return [harbor, "run", "-p", str(task_dir), "-a", ORACLE_AGENT, "-n", "1",
                "-o", str(Path(a.runs_dir) / a.run_id / "jobs"), "--job-name", name,
                "--agent-timeout-multiplier", str(a.agent_timeout_multiplier),
                "--verifier-timeout-multiplier", str(getattr(a, "verifier_timeout_multiplier", 1))]
    command = [harbor, "run", "-p", str(task_dir), "-a", "prx_agent:PrxAgent", "-m",
               "{provider}/{model}".format(**load_profile(a.profile)), "-n", "1",
               "-o", str(Path(a.runs_dir) / a.run_id / "jobs"), "--job-name", name,
               "--agent-timeout-multiplier", str(a.agent_timeout_multiplier),
               "--verifier-timeout-multiplier", str(getattr(a, "verifier_timeout_multiplier", 1))]
    options = {"binary_path": str(Path(a.binary).resolve()), "binary_sha256": digest, "git_sha": a.git_sha,
               "agent_timeout_sec": seconds, "profile": a.profile, "block_hosts": ",".join(block_hosts)}
    for key in ("key_file", "proxy_bind", "proxy_peers"):
        if getattr(a, key, None):
            options[key] = str(getattr(a, key))
    for key, value in options.items():
        command += ["--ak", f"{key}={value}"]
    return command


def launch_group(command):
    """Start Harbor as the leader of its own process group so a deadline can stop the whole tree."""
    return subprocess.Popen(command, start_new_session=True)


def kill_group(proc, sig, killpg=os.killpg):
    try:
        killpg(proc.pid, sig)
    except (ProcessLookupError, PermissionError):
        pass


def trial_outcome(trial):
    """(status, reward, error_class) of one Harbor trial directory, from its result.json.

    Field names follow record.py (`verifier_result.rewards.reward`, `exception_info.exception_type`,
    `agent_execution`); each is read defensively. `done` needs a verifier result and an agent that ran.
    """
    try:
        result = json.loads((Path(trial) / "result.json").read_text())
    except (OSError, ValueError):
        return "error", None, "no_result_json"
    if not isinstance(result, dict):
        return "error", None, "no_result_json"
    info = result.get("exception_info")
    error_class = (info.get("exception_type") if isinstance(info, dict) else None) or ("exception" if info else "")
    verifier = result.get("verifier_result")
    rewards = verifier.get("rewards") if isinstance(verifier, dict) else None
    reward = rewards.get("reward") if isinstance(rewards, dict) else None
    if isinstance(reward, bool) or not isinstance(reward, (int, float)):
        reward = None
    agent_missing = "agent_execution" in result and not result["agent_execution"]
    if reward is None:
        return "error", None, error_class or "no_verifier_result"
    if agent_missing:
        return "error", reward, error_class or "agent_did_not_run"
    return "done", reward, error_class


def stop_task_containers(cli, task, run=None):
    """Remove the containers of one task by id (names start with the task name, as the disk guard matches them)."""
    run = run or cli_run
    rc, out = run([cli, "ps", "-a", "--no-trunc", "--format", "{{.ID}} {{.Names}}"])
    if rc != 0:
        return []
    stopped = []
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].lower().startswith(task.lower() + "__"):
            if run([cli, "rm", "-f", parts[0]])[0] == 0:
                stopped.append(parts[0])
    return stopped


def write_not_run(run_dir, task, n, name, outcome, detail):
    """Marker for a unit that did not start (job or disk limit)."""
    record = {"task": task, "trial": n, "job": name, "status": "not-run", "detail": detail,
              "outcome": outcome, "error_class": "", "reward": None, "verdict": None,
              "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    path = marker(run_dir, task, n)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2) + "\n")
    return record


def archive_stale_job_dir(job):
    """Move an existing job directory aside before retrying so Harbor starts a fresh job."""
    job = Path(job)
    if not (job.exists() or job.is_symlink()):
        return None
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    base = f"{job.name}__prev-{stamp}"
    dest = job.with_name(base)
    idx = 2
    while dest.exists() or dest.is_symlink():
        dest = job.with_name(f"{base}-{idx}")
        idx += 1
    job.rename(dest)
    return dest


def run_unit(a, run_dir, task, n, dataset, digest, block_hosts, launch=launch_group, finalize=None, scan=None,
             killpg=os.killpg, deadline=None, clock=time.monotonic, halt=None, free=None, loadavg=os.getloadavg,
             pause=time.sleep, container_run=None):
    """One trial as its own Harbor job. Never raises: a failure is recorded and the run goes on.

    `deadline` is a monotonic time after which the whole job is over (--job-wall-limit-sec): a unit that
    starts after it is marked not-run, and a running unit is stopped at it.
    """
    task_dir = (Path(dataset) / task).resolve(strict=True)
    config = tomllib.loads(read_bounded(task_dir / "task.toml").decode())
    seconds = float(config["agent"]["timeout_sec"]) * a.agent_timeout_multiplier
    name = job_name(a.run_id, task, n)
    job = Path(run_dir) / "jobs" / name
    # `halt` is a dict shared by the units of one run: once a limit stops the job, later units are not-run.
    halt = halt if halt is not None else {}
    if halt.get("outcome"):
        return write_not_run(run_dir, task, n, name, halt["outcome"], "an earlier unit stopped the job")
    disk_stop = getattr(a, "disk_stop_gib", None)
    if disk_stop is not None:
        image_store = getattr(a, "image_store", Path(pins.IMAGE_STORE_DEFAULT))
        free_bytes = (free or (lambda p: shutil.disk_usage(p).free))(image_store)
        if free_bytes < disk_stop * 1024 ** 3:
            halt["outcome"] = "not-run: disk-limit"
            return write_not_run(run_dir, task, n, name, halt["outcome"],
                                 f"free {free_bytes / 1024 ** 3:.1f} GiB < {disk_stop:g} GiB on {image_store}")
    if deadline is not None and clock() >= deadline:
        halt["outcome"] = "not-run: job-limit"
        return write_not_run(run_dir, task, n, name, halt["outcome"], "job wall limit")
    load_max = getattr(a, "load_max", None)
    load_waited = 0
    if load_max is not None:
        while loadavg()[0] > load_max and load_waited < LOAD_WAIT_SEC:
            pause(30)
            load_waited += 30
    status, detail, reward, error_class, timed_out = "failed", "", None, "", False
    wall_stop, wall_kind, wall_limit, stopped_containers = None, None, None, []
    archived = None
    harbor_limit = seconds + 1800
    limits = []
    wall = getattr(a, "task_wall_limit_sec", None)
    if wall is not None:
        limits.append(("task", float(wall)))
    if deadline is not None:
        limits.append(("job", max(deadline - clock(), 0.0)))
    if limits:
        wall_kind, wall_limit = min(limits, key=lambda item: item[1])
    if wall_limit is not None and wall_limit >= harbor_limit:
        wall_kind, wall_limit = None, None
    wait_for = harbor_limit if wall_limit is None else wall_limit
    started = clock()
    try:
        archived = archive_stale_job_dir(job)
        proc = launch(harbor_command(a, task_dir, name, seconds, digest, block_hosts))
        try:
            rc = proc.wait(timeout=wait_for)
        except subprocess.TimeoutExpired:
            timed_out = True
            kill_group(proc, signal.SIGINT, killpg)
            try:
                rc = proc.wait(timeout=180)
            except subprocess.TimeoutExpired:
                kill_group(proc, signal.SIGKILL, killpg)
                rc = proc.wait(timeout=30)
            kill_group(proc, signal.SIGKILL, killpg)  # stragglers that outlived the leader
            detail = "harbor deadline"
            if wall_limit is not None:
                wall_stop = clock() - started
                detail = f"{wall_kind} wall limit"
                stopped_containers = stop_task_containers(getattr(a, "container_cli", "podman"), task,
                                                          run=container_run)
        trials = sorted(job.glob("*/config.json"))
        for cfg in trials:
            try:
                if finalize:
                    finalize(cfg.parent)
            except (ValueError, OSError, KeyError, TypeError) as error:
                rc = rc or 1
                detail = f"finalize failed: {type(error).__name__}"
            finally:
                if scan:
                    try:
                        scan(cfg.parent)
                    except ValueError:
                        rc = rc or 1
                        detail = "credential found in trial artifacts"
        if trials:
            outcome, reward, error_class = trial_outcome(trials[0].parent)
        else:
            outcome, error_class = "error", "no_trial_dir"
        if timed_out:
            status = "timeout"
        elif detail:
            status = "failed"
        elif rc != 0:
            status, detail = "failed", f"harbor exit {rc}"
        else:
            status = outcome
            detail = error_class if outcome == "error" else ""
    except Exception as error:  # a broken unit must not stop the run
        detail = f"{type(error).__name__}"
    record = {"task": task, "trial": n, "job": name, "status": status, "detail": detail,
              "error_class": error_class, "reward": reward,
              "verdict": None if reward is None else ("pass" if reward == 1.0 else "fail"),
              "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    if archived is not None:
        record["archived_job_dir"] = archived.name
    if wall_stop is not None:
        record.update({"outcome": "timeout-wall", "limit_kind": wall_kind, "limit_sec": round(wall_limit, 1),
                       "elapsed_sec": round(wall_stop, 1), "containers_stopped": stopped_containers})
    path = marker(run_dir, task, n)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2) + "\n")
    return record


def task_images(task_dir):
    """Every `docker_image` reference named anywhere in the task's task.toml (environment and verifier)."""
    found = []

    def walk(node):
        if isinstance(node, dict):
            for key, value in node.items():
                if key == "docker_image" and isinstance(value, str) and value not in found:
                    found.append(value)
                else:
                    walk(value)
        elif isinstance(node, list):
            for value in node:
                walk(value)
    walk(tomllib.loads(read_bounded(Path(task_dir) / "task.toml").decode()))
    return found


def cli_run(command):
    """Run a container CLI command; returns (returncode, stdout). Never raises."""
    try:
        done = subprocess.run(command, capture_output=True, text=True, timeout=300)
        return done.returncode, done.stdout
    except (OSError, subprocess.SubprocessError):
        return 127, ""


def same_id(iid, others):
    """True when image ID `iid` equals or is a prefix-form of any ID in `others` (podman prints short and full IDs)."""
    iid = iid.removeprefix("sha256:")
    return any(o.removeprefix("sha256:").startswith(iid) or iid.startswith(o.removeprefix("sha256:"))
               for o in others if o)


def gib(n):
    return f"{n / 1024 ** 3:.1f}"


class DiskGuard:
    """Per-task disk handling: wait for free space before a task, prune its images after its last trial.

    Baseline images present before the first task starts are never removed. Under concurrency > 1,
    active sibling tasks lease their containers' images and declared task.toml images; unowned or
    shared non-baseline images seen during overlapping windows are deferred until the last lease drops.
    """

    def __init__(self, dataset, run_dir, todo, store, cli="podman", floor_gib=pins.DISK_FLOOR_GIB,
                 free=lambda path: shutil.disk_usage(path).free, run=cli_run, sleep=time.sleep,
                 clock=time.monotonic, log=print, interval=60.0):
        self.dataset, self.run_dir, self.store, self.cli = Path(dataset), Path(run_dir), Path(store), cli
        self.floor, self.free, self.run, self.sleep, self.clock, self.log = floor_gib * 1024 ** 3, free, run, sleep, clock, log
        self.interval = interval
        self.left = {}
        for task, _ in todo:
            self.left[task] = self.left.get(task, 0) + 1
        self.state = {}
        self.baseline_ids = None
        self.active_tasks = set()
        self.deferred_prune_ids = set()
        self.lock = threading.Lock()
        self.prune_lock = threading.Lock()

    def paths(self):
        return [self.store] if str(self.store) == "/" else [self.store, Path("/")]

    def free_now(self):
        out = {}
        for path in self.paths():
            try:
                out[str(path)] = self.free(path)
            except OSError:
                pass
        return out

    def wait_for_space(self):
        """Block until every checked path has at least the floor free; log once per interval."""
        last = None
        while True:
            low = [(path, size) for path, size in self.free_now().items() if size < self.floor]
            if not low:
                return
            if last is None or self.clock() - last >= self.interval:
                for path, size in low:
                    self.log(f"pausing: free disk {gib(size)} GB < {self.floor // 1024 ** 3} GB on {path}")
                last = self.clock()
            self.sleep(min(self.interval, 5.0))

    def image_size(self, ref):
        """Bytes of a local image (reference or ID), or None when it is not present."""
        rc, out = self.run([self.cli, "image", "inspect", "--format", "{{.Size}}", ref])
        try:
            return int(out.strip()) if rc == 0 else None
        except ValueError:
            return None

    def image_ids(self):
        """IDs of every local image (including untagged and intermediate ones), or None when the listing fails."""
        rc, out = self.run([self.cli, "images", "-a", "--format", "{{.ID}}"])
        return set(out.split()) if rc == 0 else None

    def inspect_named_image_ids(self, names):
        """Local image IDs resolved from declared image references (skips images not yet pulled)."""
        ids = set()
        for name in dict.fromkeys(names or ()):
            if not name:
                continue
            rc, out = self.run([self.cli, "image", "inspect", "--format", "{{.Id}}", name])
            if rc == 0:
                for token in out.split():
                    if token.removeprefix("sha256:"):
                        ids.add(token)
        return ids

    def containers(self):
        """[(container id, name, image id)] of every container, or None when the listing fails."""
        rc, out = self.run([self.cli, "ps", "-a", "--no-trunc", "--format", "{{.ID}} {{.Names}} {{.ImageID}}"])
        if rc != 0:
            return None
        rows = [line.split() for line in out.splitlines()]
        return [(r[0], r[1], r[2]) for r in rows if len(r) == 3]

    def start(self, task):
        """Called before each unit; the first unit of a task waits for space and records the starting state."""
        with self.lock:
            entry = self.state.get(task)
            first = entry is None
            if first:
                entry = self.state[task] = {"ready": threading.Event(), "images": [], "ids_before": None,
                                            "free_before": {}, "started_at": None}
        if not first:
            entry["ready"].wait()
            return
        try:
            self.wait_for_space()
            images = task_images(self.dataset / task)
            with self.prune_lock:
                ids_before = self.image_ids()
                with self.lock:
                    if self.baseline_ids is None and not self.active_tasks and ids_before is not None:
                        self.baseline_ids = set(ids_before)
                    entry["images"] = images
                    entry["ids_before"] = ids_before
                    self.active_tasks.add(task)
            entry["free_before"] = self.free_now()
            entry["started_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        finally:
            entry["ready"].set()

    def finish(self, task):
        """Called after each unit; after the task's last unit, record sizes and remove its images and containers."""
        with self.lock:
            left = self.left.get(task, 1) - 1
            self.left[task] = left
            last = left == 0 and task in self.state
        if last:
            self.prune(task)

    def prune(self, task):
        with self.prune_lock:
            self._prune_locked(task)

    def _prune_locked(self, task):
        entry = self.state[task]
        free_after_trials = self.free_now()
        rows = self.containers() or []
        prefix = task.lower() + "__"
        mine = [row for row in rows if row[1].lower().startswith(prefix)]
        my_container_image_ids = {row[2] for row in mine if row[2]}
        others = {row[2] for row in rows if row not in mine and row[2]}
        removed, containers, kept, todo, note = [], [], [], [], ""
        for cid, _, _ in mine:
            if self.run([self.cli, "rm", "-f", cid])[0] == 0:
                containers.append(cid)
        before, after = entry.get("ids_before"), self.image_ids()
        with self.lock:
            self.active_tasks.discard(task)
            siblings = set(self.active_tasks)
            sibling_declared_names = [
                img for sib in sorted(siblings) for img in self.state.get(sib, {}).get("images", [])
            ]
            baseline = set(self.baseline_ids) if self.baseline_ids is not None else set()
            deferred_snapshot = set(self.deferred_prune_ids)
        if before is None or after is None:
            task_new = []
            sizes = {}
            note = "image listing unavailable; nothing removed"
        else:
            task_new = sorted(after - before)
            task_new_set = set(task_new)
            deferred_present = sorted(
                iid for iid in after
                if iid not in task_new_set and same_id(iid, deferred_snapshot) and not same_id(iid, baseline)
            )
            candidates = sorted(task_new_set | set(deferred_present))
            sizes = {iid: self.image_size(iid) for iid in candidates}
            my_owned_ids = set()
            sibling_declared_ids = set()
            if siblings:
                my_owned_ids = my_container_image_ids | self.inspect_named_image_ids(entry.get("images", []))
                sibling_declared_ids = self.inspect_named_image_ids(sibling_declared_names)
            for iid in candidates:
                protected = (
                    same_id(iid, baseline)
                    or same_id(iid, others)
                    or (bool(siblings) and (same_id(iid, sibling_declared_ids) or not same_id(iid, my_owned_ids)))
                )
                if protected:
                    kept.append(iid)
                else:
                    todo.append(iid)
            for _ in range(2):  # a second pass frees parents that a child held on the first
                for iid in list(todo):
                    if self.run([self.cli, "rmi", iid])[0] == 0:
                        removed.append({"id": iid, "bytes": sizes[iid] or 0})
                        todo.remove(iid)
            still_deferred = {iid for iid in kept + todo if not same_id(iid, baseline)}
            with self.lock:
                self.deferred_prune_ids = still_deferred
        free_after_prune = self.free_now()
        freed = {p: free_after_prune.get(p, 0) - v for p, v in free_after_trials.items()}
        pulled = sum(sizes[iid] for iid in task_new if sizes.get(iid))
        record = {"task": task, "images_named_by_task": entry.get("images", []),
                  "images_new": [{"id": iid, "bytes": sizes[iid]} for iid in task_new],
                  "image_bytes_pulled": pulled, "free_bytes_before": entry["free_before"],
                  "free_bytes_after_trials": free_after_trials, "free_bytes_after_prune": free_after_prune,
                  "removed_images": removed, "removed_containers": containers,
                  "kept_images_in_use": kept, "not_removed": todo, "note": note,
                  "bytes_freed": sum(r["bytes"] for r in removed), "disk_bytes_freed": freed,
                  "started_at": entry.get("started_at"),
                  "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        path = self.run_dir / "results" / f"{task}__images.json"
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(record, indent=2) + "\n")
        except OSError:
            pass
        self.log(f"pruned {task}: {len(removed)} image(s) {', '.join(r['id'] for r in removed)}, "
                 f"{len(containers)} container(s), {gib(record['bytes_freed'])} GB of images removed; "
                 f"pulled {gib(pulled)} GB; {note or 'ok'}; "
                 f"free {', '.join(f'{p} {gib(v)} GB' for p, v in free_after_prune.items())}")

    def run_unit(self, a, run_dir, task, n, dataset, digest, block, **kwargs):
        """run_unit wrapped with the guard: wait before the task's first trial, prune after its last."""
        self.start(task)
        try:
            return run_unit(a, run_dir, task, n, dataset, digest, block, **kwargs)
        finally:
            self.finish(task)


def main(argv=None):
    p = build_parser()
    a = p.parse_args(argv)
    check_args(p, a)
    profile = None if a.oracle else load_profile(a.profile)
    names = list_tasks(a.dataset_dir) if Path(a.dataset_dir).is_dir() else []
    if a.print_digest:
        print(dataset_digest(a.dataset_dir))
        return 0
    if not names and not a.tasks:
        if not a.dry_run:
            ensure_dataset(a.dataset_dir)
            names = list_tasks(a.dataset_dir)
        else:
            print(f"dataset not exported at {a.dataset_dir}: a real run first downloads "
                  f"{pins.DATASET_NAME}@{pins.DATASET_VERSION}; pass --tasks to preview a plan")
    tasks = select(names, a.subset, a.tasks)
    plan = units(tasks, a.trials)
    block = list(pins.SITE_HOSTS) + ([] if a.allow_github else list(pins.GITHUB_HOSTS))
    run_dir = Path(a.runs_dir) / a.run_id
    todo = pending(run_dir, plan)
    who = f"agent {ORACLE_AGENT} (oracle)" if a.oracle else f"profile {profile['name']} ({profile['provider']}/{profile['model']})"
    print(f"run {a.run_id}: dataset {pins.DATASET_NAME}@{pins.DATASET_VERSION}, {who}, harbor {pins.HARBOR_VERSION}")
    print(f"{len(tasks)} task(s) x {a.trials} trial(s) = {len(plan)} unit(s), {len(plan) - len(todo)} already done, "
          f"concurrency {a.concurrency}; blocked hosts: {', '.join(block)}")
    for task in tasks:
        print(f"  {task}")
    if a.dry_run:
        dry_run_report(a, tasks, todo)
        return 0
    return execute(a, run_dir, todo, block)


def dry_run_report(a, tasks, todo):
    """Exercise the digest check and the disk guard's reads without containers or waiting."""
    if Path(a.dataset_dir).is_dir() and list_tasks(a.dataset_dir):
        now = dataset_digest(a.dataset_dir)
        verdict = "match" if now == pins.DATASET_DIGEST else "MISMATCH (a real run would refuse to start)"
        print(f"dataset digest: pinned {pins.DATASET_DIGEST}, dataset {now}: {verdict}")
    else:
        print(f"dataset digest: pinned {pins.DATASET_DIGEST}; dataset not exported, not checked")
    guard = DiskGuard(a.dataset_dir, Path(a.runs_dir) / a.run_id, todo, a.image_store, a.container_cli)
    for path, size in guard.free_now().items():
        state = "ok" if size >= guard.floor else "a real run would pause"
        print(f"disk guard: {gib(size)} GB free on {path} (floor {pins.DISK_FLOOR_GIB} GB): {state}")
    for task in tasks:
        try:
            refs = task_images(Path(a.dataset_dir) / task)
        except (OSError, ValueError):
            refs = []
        print(f"  {task}: would remove after its last trial: images that appear while it runs (by ID) and its containers; named: {', '.join(refs) or 'none'}")


def execute(a, run_dir, todo, block):
    from record import finalize, scan_secrets
    from prx_agent import read_key_file  # the PRX adapter imports Harbor, so it is loaded only on the host
    version = subprocess.run([resolve_harbor(), "--version"], capture_output=True, text=True, timeout=30).stdout
    if pins.HARBOR_VERSION not in version:
        raise SystemExit(f"harbor {pins.HARBOR_VERSION} required, found: {version.strip()[:60]!r}")
    digest_now = dataset_digest(a.dataset_dir)
    if pins.DATASET_DIGEST and digest_now != pins.DATASET_DIGEST:
        raise SystemExit(f"dataset digest differs from the pin: pinned {pins.DATASET_DIGEST}, dataset {digest_now}")
    print(f"dataset digest {digest_now} matches the pin" if pins.DATASET_DIGEST else f"dataset digest {digest_now} (unpinned)")
    if not pins.DATASET_DIGEST and not a.allow_unpinned:
        raise SystemExit("pins.DATASET_DIGEST is empty: pin it (--print-digest) or pass --allow-unpinned")
    if a.oracle:
        digest, secret = "", None
    else:
        sha_file = Path(a.binary).with_name(Path(a.binary).name + ".sha256")
        digest = read_bounded(sha_file).decode().split()[0]
        secret = read_key_file(a.key_file) if a.key_file else None
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "run.json").write_text(json.dumps({
        "run_id": a.run_id, "dataset": f"{pins.DATASET_NAME}@{pins.DATASET_VERSION}",
        "dataset_digest": digest_now, "digest_pinned": bool(pins.DATASET_DIGEST),
        "harbor": pins.HARBOR_VERSION, "profile": a.profile, "oracle": a.oracle, "trials": a.trials,
        "git_sha": a.git_sha, "binary_sha256": digest, "blocked_hosts": block,
        "image_store": str(a.image_store), "disk_floor_gib": pins.DISK_FLOOR_GIB}, indent=2) + "\n")
    scan = (lambda trial: scan_secrets(trial, secret)) if secret else None
    finalize = None if a.oracle else finalize
    guard = DiskGuard(a.dataset_dir, run_dir, todo, a.image_store, a.container_cli)
    deadline = None if a.job_wall_limit_sec is None else time.monotonic() + a.job_wall_limit_sec
    halt = {}
    with ThreadPoolExecutor(max_workers=a.concurrency) as pool:
        results = list(pool.map(lambda u: guard.run_unit(a, run_dir, *u, a.dataset_dir, digest, block,
                                                         finalize=finalize, scan=scan, deadline=deadline,
                                                         halt=halt), todo))
    failed = [r for r in results if r["status"] != "done"]
    print(f"{len(results) - len(failed)} unit(s) done, {len(failed)} not done (failed, error or timeout); rerun the same command to retry the failed ones")
    if any(r.get("outcome") == "not-run: disk-limit" for r in results):
        print(f"disk limit {a.disk_stop_gib:g} GiB reached before a task: remaining tasks marked not-run: disk-limit; exit {DISK_LIMIT_EXIT}")
        return DISK_LIMIT_EXIT
    if any(r.get("outcome") == "not-run: job-limit" or r.get("limit_kind") == "job" for r in results):
        print(f"job wall limit {a.job_wall_limit_sec:g} s reached: remaining tasks marked not-run: job-limit; exit {JOB_LIMIT_EXIT}")
        return JOB_LIMIT_EXIT
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
