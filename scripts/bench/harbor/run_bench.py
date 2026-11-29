"""Terminal-Bench runner: parallel, resumable, one Harbor job per (task, trial).

Runs on the QA host under the venv python that has Harbor installed (see
run_tb2.sh). `--dry-run` prints the plan and needs neither Harbor nor podman.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import math
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import tomllib

import pins
from profile import load_profile, read_bounded

RUN_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
DATASETS = Path("/opt/ops/bench/datasets")
RUNS = Path("/opt/ops/bench/runs")
HARBOR = "/opt/ops/bench/venv/bin/harbor"


def build_parser():
    p = argparse.ArgumentParser(description="Run Terminal-Bench tasks with PRX (parallel, resumable).",
                                epilog="Run ids name a run directory; rerunning the same id resumes it.")
    p.add_argument("--profile", required=True, help="profile name under profiles/ or a TOML path")
    p.add_argument("--run-id", required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--git-sha")
    p.add_argument("--key-file", type=Path)
    p.add_argument("--runs-dir", type=Path, default=RUNS)
    p.add_argument("--dataset-dir", type=Path, default=DATASETS / f"terminal-bench-{pins.DATASET_VERSION}")
    p.add_argument("--trials", type=int, default=pins.TRIALS_DEFAULT)
    p.add_argument("--concurrency", type=int, default=pins.CONCURRENCY_DEFAULT)
    p.add_argument("--subset", type=int, help="evenly spaced sample of N tasks (dry runs)")
    p.add_argument("--tasks", help="comma-separated task names (overrides the dataset listing)")
    p.add_argument("--agent-timeout-multiplier", type=float, default=1)
    p.add_argument("--proxy-bind")
    p.add_argument("--proxy-peers")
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
    if a.trials < pins.TRIALS_DEFAULT and not a.dry_run and a.subset is None and not a.tasks:
        p.error(f"a submittable run needs at least {pins.TRIALS_DEFAULT} trials")
    if not (a.dry_run or a.print_digest) and not (a.binary and a.git_sha):
        p.error("--binary and --git-sha are required")


def list_tasks(dataset):
    return sorted(f.parent.name for f in Path(dataset).glob("*/task.toml"))


def ensure_dataset(dataset, run=subprocess.run):
    """Export the pinned dataset once; flatten the dataset-name directory Harbor adds."""
    dataset = Path(dataset)
    if not list_tasks(dataset):
        run([HARBOR, "download", f"{pins.DATASET_NAME}@{pins.DATASET_VERSION}", "-o", str(dataset)],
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
    command = [HARBOR, "run", "-p", str(task_dir), "-a", "prx_agent:PrxAgent", "-m",
               "{provider}/{model}".format(**load_profile(a.profile)), "-n", "1",
               "-o", str(Path(a.runs_dir) / a.run_id / "jobs"), "--job-name", name,
               "--agent-timeout-multiplier", str(a.agent_timeout_multiplier)]
    options = {"binary_path": str(Path(a.binary).resolve()), "binary_sha256": digest, "git_sha": a.git_sha,
               "agent_timeout_sec": seconds, "profile": a.profile, "block_hosts": ",".join(block_hosts)}
    for key in ("key_file", "proxy_bind", "proxy_peers"):
        if getattr(a, key, None):
            options[key] = str(getattr(a, key))
    for key, value in options.items():
        command += ["--ak", f"{key}={value}"]
    return command


def run_unit(a, run_dir, task, n, dataset, digest, block_hosts, launch=subprocess.Popen, finalize=None, scan=None):
    """One trial as its own Harbor job. Never raises: a failure is recorded and the run goes on."""
    task_dir = (Path(dataset) / task).resolve(strict=True)
    config = tomllib.loads(read_bounded(task_dir / "task.toml").decode())
    seconds = float(config["agent"]["timeout_sec"]) * a.agent_timeout_multiplier
    name = job_name(a.run_id, task, n)
    job = Path(run_dir) / "jobs" / name
    status, detail = "failed", ""
    try:
        proc = launch(harbor_command(a, task_dir, name, seconds, digest, block_hosts))
        try:
            rc = proc.wait(timeout=seconds + 1800)
        except subprocess.TimeoutExpired:
            proc.send_signal(signal.SIGINT)
            try:
                rc = proc.wait(timeout=180)
            except subprocess.TimeoutExpired:
                proc.kill()
                rc = proc.wait(timeout=30)
            detail = "harbor deadline"
        trials = list(job.glob("*/config.json"))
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
        status = "done" if rc == 0 and trials and not detail else "failed"
        detail = detail or ("" if rc == 0 else f"harbor exit {rc}")
    except Exception as error:  # a broken unit must not stop the run
        detail = f"{type(error).__name__}"
    record = {"task": task, "trial": n, "job": name, "status": status, "detail": detail,
              "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    path = marker(run_dir, task, n)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2) + "\n")
    return record


def main(argv=None):
    p = build_parser()
    a = p.parse_args(argv)
    check_args(p, a)
    profile = load_profile(a.profile)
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
    print(f"run {a.run_id}: dataset {pins.DATASET_NAME}@{pins.DATASET_VERSION}, profile {profile['name']} "
          f"({profile['provider']}/{profile['model']}), harbor {pins.HARBOR_VERSION}")
    print(f"{len(tasks)} task(s) x {a.trials} trial(s) = {len(plan)} unit(s), {len(plan) - len(todo)} already done, "
          f"concurrency {a.concurrency}; blocked hosts: {', '.join(block)}")
    for task in tasks:
        print(f"  {task}")
    if a.dry_run:
        return 0
    return execute(a, run_dir, todo, block)


def execute(a, run_dir, todo, block):
    from record import finalize, scan_secrets
    from prx_agent import read_key_file
    version = subprocess.run([HARBOR, "--version"], capture_output=True, text=True, timeout=30).stdout
    if pins.HARBOR_VERSION not in version:
        raise SystemExit(f"harbor {pins.HARBOR_VERSION} required, found: {version.strip()[:60]!r}")
    digest_now = dataset_digest(a.dataset_dir)
    if pins.DATASET_DIGEST and digest_now != pins.DATASET_DIGEST:
        raise SystemExit("dataset digest differs from pins.DATASET_DIGEST")
    if not pins.DATASET_DIGEST and not a.allow_unpinned:
        raise SystemExit("pins.DATASET_DIGEST is empty: pin it (--print-digest) or pass --allow-unpinned")
    sha_file = Path(a.binary).with_name(Path(a.binary).name + ".sha256")
    digest = read_bounded(sha_file).decode().split()[0]
    secret = read_key_file(a.key_file) if a.key_file else None
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "run.json").write_text(json.dumps({
        "run_id": a.run_id, "dataset": f"{pins.DATASET_NAME}@{pins.DATASET_VERSION}",
        "dataset_digest": digest_now, "digest_pinned": bool(pins.DATASET_DIGEST),
        "harbor": pins.HARBOR_VERSION, "profile": a.profile, "trials": a.trials,
        "git_sha": a.git_sha, "binary_sha256": digest, "blocked_hosts": block}, indent=2) + "\n")
    scan = (lambda trial: scan_secrets(trial, secret)) if secret else None
    with ThreadPoolExecutor(max_workers=a.concurrency) as pool:
        results = list(pool.map(lambda u: run_unit(a, run_dir, *u, a.dataset_dir, digest, block,
                                                   finalize=finalize, scan=scan), todo))
    failed = [r for r in results if r["status"] != "done"]
    print(f"{len(results) - len(failed)} unit(s) done, {len(failed)} failed; rerun the same command to retry the failed ones")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
