import argparse
import io
import json
import os
from contextlib import redirect_stdout
from pathlib import Path
import subprocess
import tempfile
import threading
import signal
import time
import unittest
import unittest.mock
from unittest.mock import Mock

import run_bench


def write_result(run_dir, task, n, result):
    trial = Path(run_dir) / "jobs" / run_bench.job_name("r1", task, n) / "t"
    trial.mkdir(parents=True, exist_ok=True)
    (trial / "config.json").write_text("{}")
    (trial / "result.json").write_text(json.dumps(result))


def make_dataset(root, names):
    for name in names:
        (root / name).mkdir(parents=True)
        (root / name / "task.toml").write_text("[agent]\ntimeout_sec = 100\n")


class RunBenchTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.dataset = self.root / "ds"
        make_dataset(self.dataset, ["a", "b", "c", "d"])
        self.args = argparse.Namespace(profile="mock", run_id="r1", runs_dir=self.root / "runs", binary=self.root / "prx",
                                       git_sha="x", agent_timeout_multiplier=1, key_file=None,
                                       proxy_bind=None, proxy_peers=None)

    def test_select_is_even_and_deterministic(self):
        names = [f"t{i}" for i in range(10)]
        self.assertEqual(run_bench.select(names, 2), ["t0", "t5"])
        self.assertEqual(run_bench.select(names, 20), sorted(names))
        self.assertEqual(run_bench.select(names, None, "z,y"), ["y", "z"])
        with self.assertRaises(ValueError):
            run_bench.select(names, None, "../x")

    def test_dry_run_prints_plan_and_starts_nothing(self):
        out = io.StringIO()
        with redirect_stdout(out):
            rc = run_bench.main(["--profile", "mock", "--run-id", "r1", "--subset", "2", "--trials", "3",
                                 "--dataset-dir", str(self.dataset), "--runs-dir", str(self.root / "runs"), "--dry-run"])
        self.assertEqual(rc, 0)
        text = out.getvalue()
        self.assertIn("2 task(s) x 3 trial(s) = 6 unit(s)", text)
        self.assertIn("tbench.ai", text)
        self.assertFalse((self.root / "runs").exists())

    def test_run_id_and_trial_floor_validated(self):
        with self.assertRaises(SystemExit):
            run_bench.main(["--profile", "mock", "--run-id", "../x", "--dry-run"])
        with self.assertRaises(SystemExit):
            run_bench.main(["--profile", "mock", "--run-id", "r", "--trials", "2", "--binary", "b", "--git-sha", "x"])

    def test_resume_skips_done_and_retries_failed(self):
        run_dir = self.root / "runs" / "r1"
        plan = run_bench.units(["a", "b"], 2)
        proc = Mock()
        proc.wait.return_value = 0
        for task, n in plan[:2]:
            def launch_ok(_cmd, t=task, num=n):
                write_result(run_dir, t, num,
                             {"agent_execution": {"x": 1}, "verifier_result": {"rewards": {"reward": 1.0}}})
                return proc
            run_bench.run_unit(self.args, run_dir, task, n, self.dataset, "d", [], launch=launch_ok)
        self.assertEqual(run_bench.pending(run_dir, plan), plan[2:])
        failing = Mock()
        failing.wait.return_value = 3
        record = run_bench.run_unit(self.args, run_dir, "b", 2, self.dataset, "d", [], launch=lambda c: failing)
        self.assertEqual(record["status"], "failed")
        self.assertIn(("b", 2), run_bench.pending(run_dir, plan))

    def test_unit_survives_launch_error_and_timeout(self):
        run_dir = self.root / "runs" / "r1"

        def boom(_):
            raise OSError("no harbor")
        self.assertEqual(run_bench.run_unit(self.args, run_dir, "a", 1, self.dataset, "d", [], launch=boom)["status"], "failed")
        stuck = Mock()
        stuck.wait.side_effect = [subprocess.TimeoutExpired("h", 1), subprocess.TimeoutExpired("h", 1), -9]
        stuck.pid = 4242
        killpg = Mock()
        record = run_bench.run_unit(self.args, run_dir, "a", 2, self.dataset, "d", [], launch=lambda c: stuck,
                                    killpg=killpg)
        self.assertEqual(record["status"], "timeout")
        signals = [c.args for c in killpg.call_args_list]
        self.assertEqual(signals[0], (4242, signal.SIGINT))
        self.assertIn((4242, signal.SIGKILL), signals)

    def test_launch_starts_a_process_group(self):
        with unittest.mock.patch("subprocess.Popen") as popen:
            run_bench.launch_group(["x"])
        self.assertTrue(popen.call_args.kwargs["start_new_session"])

    def test_status_error_without_verifier_or_agent(self):
        run_dir = self.root / "runs" / "r1"
        proc = Mock()
        proc.wait.return_value = 0
        cases = {
            "a": ({"exception_info": {"exception_type": "EnvironmentStartError"}}, "error", "EnvironmentStartError", None),
            "b": ({"agent_execution": {"x": 1}}, "error", "no_verifier_result", None),
            "c": ({"agent_execution": None, "verifier_result": {"rewards": {"reward": 1.0}}}, "error", "agent_did_not_run", 1.0),
            "d": ({"agent_execution": {"x": 1}, "verifier_result": {"rewards": {"reward": 0.0}}}, "done", "", 0.0),
        }
        for task, (result, status, error_class, reward) in cases.items():
            def launch_case(_cmd, t=task, res=result):
                write_result(run_dir, t, 1, res)
                return proc
            record = run_bench.run_unit(self.args, run_dir, task, 1, self.dataset, "d", [], launch=launch_case)
            self.assertEqual((record["status"], record["error_class"], record["reward"]), (status, error_class, reward), task)
        self.assertEqual(json.loads(run_bench.marker(run_dir, "d", 1).read_text())["verdict"], "fail")
        self.assertEqual(len(run_bench.pending(run_dir, run_bench.units(["a", "b", "c", "d"], 1))), 3)

    def test_oracle_command_has_no_model_or_key(self):
        self.args.oracle = True
        command = run_bench.harbor_command(self.args, self.dataset / "a", "r1__a__t1", 100, "", [])
        self.assertIn("oracle", command)
        self.assertNotIn("-m", command)
        self.assertNotIn("--ak", command)
        out = io.StringIO()
        with redirect_stdout(out):
            rc = run_bench.main(["--oracle", "--run-id", "r1", "--tasks", "a", "--dataset-dir", str(self.dataset),
                                 "--runs-dir", str(self.root / "runs"), "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertIn("oracle", out.getvalue())
        with self.assertRaises(SystemExit):
            run_bench.main(["--run-id", "r1", "--dry-run"])

    def test_command_pins_profile_hosts_and_never_a_secret(self):
        command = run_bench.harbor_command(self.args, self.dataset / "a", "r1__a__t1", 100, "dig", ["tbench.ai"])
        joined = " ".join(command)
        self.assertIn("profile=mock", joined)
        self.assertIn("block_hosts=tbench.ai", joined)
        self.assertIn("-m mock/mock", joined)
        self.assertNotIn("-t ", joined)

    def test_concurrency_is_bounded(self):
        from concurrent.futures import ThreadPoolExecutor
        active, peak, lock = [0], [0], threading.Lock()

        def launch(_):
            proc = Mock()

            def wait(timeout=None):
                with lock:
                    active[0] += 1
                    peak[0] = max(peak[0], active[0])
                time.sleep(0.05)
                with lock:
                    active[0] -= 1
                return 0
            proc.wait = wait
            return proc
        run_dir = self.root / "runs" / "r1"
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(lambda u: run_bench.run_unit(self.args, run_dir, *u, self.dataset, "d", [], launch=launch),
                          run_bench.units(["a", "b", "c", "d"], 1)))
        self.assertEqual(peak[0], 2)

    def test_digest_is_stable_and_flatten(self):
        first = run_bench.dataset_digest(self.dataset)
        self.assertEqual(first, run_bench.dataset_digest(self.dataset))
        (self.dataset / "a" / "task.toml").write_text("changed")
        self.assertNotEqual(first, run_bench.dataset_digest(self.dataset))
        nested = self.root / "ds2"
        make_dataset(nested / "terminal-bench", ["x"])
        run_bench.ensure_dataset(nested, run=Mock())
        self.assertEqual(run_bench.list_tasks(nested), ["x"])

    def test_retry_archives_stale_job_dir(self):
        run_dir = self.root / "runs" / "r1"
        name = run_bench.job_name("r1", "a", 1)
        job = run_dir / "jobs" / name
        write_result(run_dir, "a", 1, {"exception_info": {"exception_type": "StaleError"}})
        proc = Mock()
        proc.wait.return_value = 0

        def launch_fresh(_cmd):
            # Harbor must see a clean job path rather than the stale error directory.
            self.assertFalse(job.exists())
            write_result(run_dir, "a", 1,
                         {"agent_execution": {"x": 1}, "verifier_result": {"rewards": {"reward": 1.0}}})
            return proc

        record = run_bench.run_unit(self.args, run_dir, "a", 1, self.dataset, "d", [], launch=launch_fresh)
        self.assertEqual(record["status"], "done")
        self.assertEqual(record["reward"], 1.0)
        self.assertIn("archived_job_dir", record)
        archived = run_dir / "jobs" / record["archived_job_dir"]
        self.assertTrue(archived.is_dir())
        self.assertIn("StaleError", (archived / "t" / "result.json").read_text())

        # Second archive in the same second gets a distinct suffix rather than colliding.
        second = run_bench.archive_stale_job_dir(job)
        self.assertIsNotNone(second)
        self.assertNotEqual(second.name, archived.name)
        self.assertTrue(second.is_dir())

    def test_task_wall_limit_stops_harbor_and_containers(self):
        run_dir = self.root / "runs" / "r1"
        self.args.task_wall_limit_sec = 5.0
        self.args.container_cli = "podman"
        stuck = Mock()
        stuck.wait.side_effect = [subprocess.TimeoutExpired("h", 5), 0]
        stuck.pid = 7777
        killpg = Mock()
        podman = FakePodman({}, [("c1", "a__t1__env-1", "img1"), ("c2", "b__t1__env-1", "img2")])
        times = iter([100.0, 105.5])
        record = run_bench.run_unit(self.args, run_dir, "a", 1, self.dataset, "d", [],
                                    launch=lambda c: stuck, killpg=killpg,
                                    clock=lambda: next(times), container_run=podman)
        self.assertEqual(record["status"], "timeout")
        self.assertEqual(record["outcome"], "timeout-wall")
        self.assertEqual(record["limit_kind"], "task")
        self.assertEqual(record["containers_stopped"], ["c1"])
        self.assertEqual(podman.containers, [("c2", "b__t1__env-1", "img2")])

    def test_job_wall_limit_and_disk_stop_halt_later_units(self):
        run_dir = self.root / "runs" / "r1"
        halt = {}
        r1 = run_bench.run_unit(self.args, run_dir, "a", 1, self.dataset, "d", [],
                                deadline=10.0, clock=lambda: 12.0, halt=halt)
        self.assertEqual(r1["status"], "not-run")
        self.assertEqual(r1["outcome"], "not-run: job-limit")
        r2 = run_bench.run_unit(self.args, run_dir, "b", 1, self.dataset, "d", [],
                                deadline=100.0, clock=lambda: 12.0, halt=halt)
        self.assertEqual(r2["outcome"], "not-run: job-limit")

        self.args.disk_stop_gib = 10.0
        self.args.image_store = self.root
        halt_disk = {}
        r3 = run_bench.run_unit(self.args, run_dir, "c", 1, self.dataset, "d", [],
                                halt=halt_disk, free=lambda p: 5 * 1024 ** 3)
        self.assertEqual(r3["status"], "not-run")
        self.assertEqual(r3["outcome"], "not-run: disk-limit")

    def test_load_max_waits_until_load_drops(self):
        run_dir = self.root / "runs" / "r1"
        self.args.load_max = 2.0
        loads = iter([(4.0, 0.0, 0.0), (3.0, 0.0, 0.0), (1.5, 0.0, 0.0)])
        slept = []
        proc = Mock()
        proc.wait.return_value = 0

        def launch_ok(_cmd):
            write_result(run_dir, "a", 1,
                         {"agent_execution": {"x": 1}, "verifier_result": {"rewards": {"reward": 1.0}}})
            return proc

        record = run_bench.run_unit(self.args, run_dir, "a", 1, self.dataset, "d", [],
                                    launch=launch_ok, loadavg=lambda: next(loads), pause=slept.append)
        self.assertEqual(record["status"], "done")
        self.assertEqual(slept, [30, 30])

    def test_bench_harbor_env_override_and_limit_flag_validation(self):
        with unittest.mock.patch.dict(os.environ, {"BENCH_HARBOR": "/custom/bin/harbor"}):
            cmd = run_bench.harbor_command(self.args, self.dataset / "a", "r1__a__t1", 100, "dig", [])
        self.assertEqual(cmd[0], "/custom/bin/harbor")
        for flag in ("--task-wall-limit-sec", "--job-wall-limit-sec", "--disk-stop-gib", "--load-max"):
            with self.assertRaises(SystemExit):
                run_bench.main(["--profile", "mock", "--run-id", "r1", flag, "0", "--dry-run"])


class FakePodman:
    """Stateful, thread-safe stand-in for the container CLI: images by ID, optional tags, and containers."""

    def __init__(self, images, containers, tags=None, mutate_delay=0.0):
        self.images = dict(images)
        self.containers = list(containers)
        self.tags = dict(tags or {})
        self.calls = []
        self.failed_rmis = []
        self.active_mutators = 0
        self.peak_mutators = 0
        self.mutate_delay = mutate_delay
        self._lock = threading.Lock()

    def pull(self, iid, size, tag=None):
        with self._lock:
            self.images[iid] = size
            if tag:
                self.tags[tag] = iid

    def add_container(self, cid, name, iid):
        with self._lock:
            self.containers.append((cid, name, iid))

    def _resolve_ref_locked(self, ref):
        mapped = self.tags.get(ref, ref)
        if mapped in self.images:
            return mapped
        clean = mapped.removeprefix("sha256:")
        for iid in self.images:
            iid_clean = iid.removeprefix("sha256:")
            if iid_clean.startswith(clean) or clean.startswith(iid_clean):
                return iid
        return mapped

    def __call__(self, command):
        verb = command[1]
        is_mutation = verb in ("rm", "rmi")
        with self._lock:
            self.calls.append(command[1:])
            if is_mutation:
                self.active_mutators += 1
                self.peak_mutators = max(self.peak_mutators, self.active_mutators)
        try:
            if is_mutation and self.mutate_delay > 0:
                time.sleep(self.mutate_delay)
            with self._lock:
                if verb == "images":
                    return 0, "\n".join(self.images) + ("\n" if self.images else "")
                if verb == "ps":
                    if "{{.ImageID}}" in command[-1]:
                        return 0, "".join(f"{c} {n} {i}\n" for c, n, i in self.containers)
                    return 0, "".join(f"{c} {n}\n" for c, n, _ in self.containers)
                if verb == "image":
                    raw_ref = command[-1]
                    target = self._resolve_ref_locked(raw_ref)
                    if "{{.Id}}" in command or "{{.ID}}" in command:
                        if target not in self.images:
                            return 1, ""
                        inspected_id = self.tags.get(raw_ref, target)
                        return 0, f"{inspected_id}\n"
                    size = self.images.get(target)
                    return (0, f"{size}\n") if size is not None else (1, "")
                if verb == "rm":
                    self.containers = [c for c in self.containers if c[0] != command[-1]]
                    return 0, ""
                if verb == "rmi":
                    iid = self._resolve_ref_locked(command[-1])
                    if iid not in self.images or any(
                        run_bench.same_id(iid, [c[2]]) for c in self.containers
                    ):
                        self.failed_rmis.append(command[-1])
                        return 1, ""
                    del self.images[iid]
                    self.tags = {
                        k: v for k, v in self.tags.items()
                        if not run_bench.same_id(iid, [v])
                    }
                    return 0, ""
                return 1, ""
        finally:
            if is_mutation:
                with self._lock:
                    self.active_mutators -= 1


IMAGES_JSON_KEYS = {
    "task", "images_named_by_task", "images_new", "image_bytes_pulled",
    "free_bytes_before", "free_bytes_after_trials", "free_bytes_after_prune",
    "removed_images", "removed_containers", "kept_images_in_use", "not_removed",
    "note", "bytes_freed", "disk_bytes_freed", "started_at", "finished_at",
}


class DiskGuardTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        make_dataset(self.root / "ds", ["t1", "t2", "t3", "t4"])
        self.logs = []

    def set_task_images(self, task, *docker_images):
        lines = ["[agent]", "timeout_sec = 100"]
        if docker_images:
            lines += ["", "[environment]", f'docker_image = "{docker_images[0]}"']
        for idx, extra in enumerate(docker_images[1:], start=1):
            lines += ["", f"[verifier.extra_{idx}]", f'docker_image = "{extra}"']
        (self.root / "ds" / task / "task.toml").write_text("\n".join(lines) + "\n")

    def read_images_record(self, task):
        record = json.loads((self.root / "run" / "results" / f"{task}__images.json").read_text())
        self.assertEqual(set(record.keys()), IMAGES_JSON_KEYS, f"schema mismatch for {task}")
        return record

    def guard(self, podman, todo=(("t1", 1),)):
        return run_bench.DiskGuard(self.root / "ds", self.root / "run", list(todo), self.root, run=podman,
                                   free=lambda p: 10 * 1024 ** 3, log=self.logs.append)

    def test_prune_removes_only_new_image_ids_and_task_containers(self):
        podman = FakePodman({"aaa": 100, "bbb": 200}, [])
        guard = self.guard(podman)
        guard.start("t1")
        podman.images.update({"ccc": 707, "ddd": 251})  # untagged images the task pulled
        podman.containers = [("c1", "t1__x__env-main-1", "ccc"), ("c2", "other__y__env-main-1", "bbb")]
        guard.finish("t1")
        record = self.read_images_record("t1")
        self.assertEqual(sorted(r["id"] for r in record["removed_images"]), ["ccc", "ddd"])
        self.assertEqual(record["removed_containers"], ["c1"])
        self.assertEqual(record["bytes_freed"], 958)
        self.assertEqual(sorted(podman.images), ["aaa", "bbb"])
        self.assertEqual(podman.containers, [("c2", "other__y__env-main-1", "bbb")])
        self.assertIn("2 image(s)", self.logs[-1])

    def test_single_concurrency_sequential_tasks_preserve_behavior_and_schema(self):
        self.set_task_images("t1", "bench/t1:v1")
        self.set_task_images("t2", "bench/t2:v1")
        podman = FakePodman({"img_host": 512}, [], tags={"host:base": "img_host"})
        guard = self.guard(podman, todo=[("t1", 1), ("t2", 1)])

        guard.start("t1")
        podman.pull("img_t1", 300, tag="bench/t1:v1")
        podman.pull("img_t1_layer", 120)
        podman.add_container("c_t1", "t1__trial1__env-1", "img_t1")
        guard.finish("t1")

        r1 = self.read_images_record("t1")
        self.assertEqual(r1["images_named_by_task"], ["bench/t1:v1"])
        self.assertEqual([x["id"] for x in r1["images_new"]], ["img_t1", "img_t1_layer"])
        self.assertEqual(r1["image_bytes_pulled"], 420)
        self.assertEqual(sorted(x["id"] for x in r1["removed_images"]), ["img_t1", "img_t1_layer"])
        self.assertEqual(r1["kept_images_in_use"], [])
        self.assertEqual(r1["not_removed"], [])
        self.assertEqual(sorted(podman.images), ["img_host"])

        guard.start("t2")
        podman.pull("img_t2", 640, tag="bench/t2:v1")
        podman.add_container("c_t2", "t2__trial1__env-1", "img_t2")
        guard.finish("t2")

        r2 = self.read_images_record("t2")
        self.assertEqual([x["id"] for x in r2["removed_images"]], ["img_t2"])
        self.assertEqual(r2["bytes_freed"], 640)
        self.assertEqual(sorted(podman.images), ["img_host"])
        self.assertEqual(guard.deferred_prune_ids, set())

    def test_image_used_by_another_task_is_kept(self):
        podman = FakePodman({"aaa": 1}, [])
        guard = self.guard(podman)
        guard.start("t1")
        podman.images.update({"new1": 5, "shared": 7})
        podman.containers = [("c9", "t2__z__env-main-1", "shared")]
        guard.finish("t1")
        self.assertEqual(sorted(podman.images), ["aaa", "shared"])
        record = self.read_images_record("t1")
        self.assertEqual(record["kept_images_in_use"], ["shared"])

    def test_listing_failure_removes_nothing(self):
        podman = FakePodman({"aaa": 1}, [])
        guard = self.guard(lambda command: (1, "") if command[1] == "images" else podman(command))
        guard.start("t1")
        podman.images["zzz"] = 3
        guard.finish("t1")
        self.assertIn("zzz", podman.images)
        self.assertIn("nothing removed", self.logs[-1])

    def test_same_id_handles_short_and_full_forms(self):
        self.assertTrue(run_bench.same_id("abc123", ["sha256:abc123def456"]))
        self.assertFalse(run_bench.same_id("abc123", ["fff"]))

    def test_inflight_pull_race_keeps_sibling_pulled_images_and_drains_on_finish(self):
        self.set_task_images("t1", "bench/a:1.0")
        self.set_task_images("t2", "bench/b:1.0")
        podman = FakePodman({"img_host": 100}, [])
        guard = self.guard(podman, todo=[("t1", 1), ("t2", 1)])

        # Both tasks start concurrently (ids_before == {"img_host"} for both).
        guard.start("t1")
        guard.start("t2")

        # Task 1 pulls its image + an untagged transient layer, and starts its container.
        podman.pull("img_a", 400, tag="bench/a:1.0")
        podman.pull("img_transient", 90)
        podman.add_container("ca", "t1__trial1__env-1", "img_a")

        # Task 2 pulls its declared image AND an undeclared base layer, before creating any container!
        podman.pull("img_b", 750, tag="bench/b:1.0")
        podman.pull("img_b_unowned_base", 250)

        # Task 1 finishes while Task 2 is still pulling/building without a container yet.
        guard.finish("t1")
        r1 = self.read_images_record("t1")
        self.assertEqual([x["id"] for x in r1["removed_images"]], ["img_a"],
                         "Task 1 must reclaim its own image immediately to free disk")
        self.assertNotIn("img_a", podman.images)
        self.assertIn("img_b", podman.images, "Sibling Task 2 declared pull must not be deleted")
        self.assertIn("img_b_unowned_base", podman.images, "Unowned in-flight pull must not be deleted")
        self.assertIn("img_transient", podman.images, "Unowned layer deferred until active siblings drain")
        self.assertEqual(sorted(r1["kept_images_in_use"]),
                         ["img_b", "img_b_unowned_base", "img_transient"])

        # Task 2 now starts its container using img_b and finishes (`active_tasks` becomes empty).
        podman.add_container("cb", "t2__trial1__env-1", "img_b")
        guard.finish("t2")
        r2 = self.read_images_record("t2")
        self.assertEqual(sorted(x["id"] for x in r2["removed_images"]),
                         ["img_b", "img_b_unowned_base", "img_transient"])
        self.assertEqual(sorted(podman.images), ["img_host"])
        self.assertEqual(guard.deferred_prune_ids, set())
        self.assertEqual(podman.failed_rmis, [])

    def test_overlapping_window_orphan_reclaimed_when_pulled_before_sibling_start(self):
        self.set_task_images("t1", "bench/a:1.0")
        self.set_task_images("t2", "bench/b:1.0")
        podman = FakePodman({"img_host": 100}, [])
        guard = self.guard(podman, todo=[("t1", 1), ("t2", 1)])

        # Task 1 starts alone and pulls both its image and an untagged intermediate layer.
        guard.start("t1")
        podman.pull("img_a", 300, tag="bench/a:1.0")
        podman.pull("img_orphan_candidate", 180)
        podman.add_container("ca", "t1__trial1__env-1", "img_a")

        # Task 2 starts AFTER img_orphan_candidate already exists, so ids_before_t2 contains it!
        guard.start("t2")
        podman.pull("img_b", 500, tag="bench/b:1.0")
        podman.add_container("cb", "t2__trial1__env-1", "img_b")

        # Task 1 finishes while Task 2 is active: img_a is freed, img_orphan_candidate is deferred.
        guard.finish("t1")
        self.assertNotIn("img_a", podman.images)
        self.assertIn("img_orphan_candidate", podman.images)
        self.assertIn("img_orphan_candidate", guard.deferred_prune_ids)

        # Task 2 finishes: img_orphan_candidate must be reclaimed even though it pre-dated Task 2's start.
        guard.finish("t2")
        r2 = self.read_images_record("t2")
        self.assertEqual([x["id"] for x in r2["images_new"]], ["img_b"])
        self.assertEqual(sorted(x["id"] for x in r2["removed_images"]), ["img_b", "img_orphan_candidate"])
        self.assertEqual(sorted(podman.images), ["img_host"])
        self.assertEqual(guard.deferred_prune_ids, set())

    def test_shared_image_lease_across_siblings_and_baseline_never_removed(self):
        # t1 and t2 share python:3.12-slim; t1 also declares a pre-existing baseline host image;
        # t3 uses an unrelated image so we verify shared lease drops as soon as t2 finishes (even while t3 runs).
        self.set_task_images("t1", "python:3.12-slim", "ubuntu:24.04")
        self.set_task_images("t2", "python:3.12-slim")
        self.set_task_images("t3", "node:20-slim")
        host_short = "111122223333"
        shared_short = "aaaabbbbcccc"
        shared_full = "sha256:aaaabbbbcccc0000111122223333444455556666777788889999aaaabbbbcccc"
        node_short = "ddddeeeeffff"
        podman = FakePodman({host_short: 900}, [], tags={"ubuntu:24.04": host_short})
        guard = self.guard(podman, todo=[("t1", 1), ("t2", 1), ("t3", 1)])

        guard.start("t1")
        podman.pull(shared_short, 850)
        # Simulate podman image inspect returning full sha256:<64-hex> while podman images returns 12-char short ID.
        podman.tags["python:3.12-slim"] = shared_full
        podman.add_container("c1", "t1__trial1__env-1", shared_full)

        # t2 starts after shared image is pulled (and has not created its container yet).
        guard.start("t2")

        # t1 finishes first while t2 still holds a declared lease on python:3.12-slim.
        guard.finish("t1")
        r1 = self.read_images_record("t1")
        self.assertEqual(r1["removed_images"], [])
        self.assertEqual(r1["kept_images_in_use"], [shared_short])
        self.assertIn(shared_short, podman.images)
        self.assertIn(host_short, podman.images)

        # t3 starts in parallel with t2 on an unrelated image.
        guard.start("t3")
        podman.pull(node_short, 620, tag="node:20-slim")
        podman.add_container("c3", "t3__trial1__env-1", node_short)

        # t2 runs its container on shared image and finishes while t3 is still active:
        # last lease on python:3.12-slim drops, so shared_short is removed immediately!
        podman.add_container("c2", "t2__trial1__env-1", shared_full)
        guard.finish("t2")
        r2 = self.read_images_record("t2")
        self.assertEqual([x["id"] for x in r2["removed_images"]], [shared_short])
        self.assertNotIn(shared_short, podman.images)
        self.assertIn(node_short, podman.images)
        self.assertIn(host_short, podman.images)

        # t3 finishes; baseline host image remains untouched.
        guard.finish("t3")
        self.assertEqual(sorted(podman.images), [host_short])
        self.assertEqual(guard.deferred_prune_ids, set())
        self.assertEqual(podman.failed_rmis, [])

    def test_concurrent_four_threads_finish_have_zero_races_and_zero_double_rmi(self):
        from concurrent.futures import ThreadPoolExecutor

        self.set_task_images("t1", "python:3.12-slim", "bench/t1:1.0")
        self.set_task_images("t2", "python:3.12-slim", "bench/t2:1.0")
        self.set_task_images("t3", "bench/t3:1.0")
        self.set_task_images("t4", "bench/t4:1.0")

        podman = FakePodman({"img_host": 1024}, [], mutate_delay=0.005)
        todo = [("t1", 1), ("t1", 2), ("t2", 1), ("t3", 1), ("t4", 1)]
        guard = self.guard(podman, todo=todo)

        # Pre-start all 4 tasks across worker threads, pull private + shared + transient images,
        # then synchronize 4 finishing threads on a barrier so finish()/prune() collide head-on.
        finish_barrier = threading.Barrier(4)
        pull_lock = threading.Lock()

        def run_first_trial_of_t1():
            guard.start("t1")
            with pull_lock:
                if "img_shared" not in podman.images:
                    podman.pull("img_shared", 700, tag="python:3.12-slim")
                podman.pull("img_t1", 310, tag="bench/t1:1.0")
                podman.pull("img_unowned_layer", 95)
            podman.add_container("c_t1_1", "t1__t1__env-1", "img_t1")
            guard.finish("t1")  # trial 1 of 2: must NOT prune t1 yet

        run_first_trial_of_t1()
        self.assertIn("img_t1", podman.images, "t1 still has trial 2 pending")

        def worker(task, trial):
            guard.start(task)
            with pull_lock:
                if "img_shared" not in podman.images:
                    podman.pull("img_shared", 700, tag="python:3.12-slim")
                priv = f"img_{task}"
                if priv not in podman.images:
                    podman.pull(priv, 300, tag=f"bench/{task}:1.0")
            cid = f"c_{task}_{trial}"
            used = "img_shared" if task == "t2" else f"img_{task}"
            podman.add_container(cid, f"{task}__t{trial}__env-1", used)
            finish_barrier.wait(timeout=5.0)
            guard.finish(task)

        with ThreadPoolExecutor(max_workers=4) as pool:
            futures = [
                pool.submit(worker, "t1", 2),
                pool.submit(worker, "t2", 1),
                pool.submit(worker, "t3", 1),
                pool.submit(worker, "t4", 1),
            ]
            for fut in futures:
                fut.result(timeout=10.0)

        self.assertEqual(podman.peak_mutators, 1, "prune_lock must serialize all rm/rmi mutations")
        self.assertEqual(podman.failed_rmis, [], "zero double-rmi errors allowed under 4-thread contention")
        self.assertEqual(guard.active_tasks, set())
        self.assertEqual(guard.deferred_prune_ids, set())
        self.assertEqual(podman.containers, [])
        self.assertEqual(sorted(podman.images), ["img_host"])

        removed_across_all = []
        for task in ("t1", "t2", "t3", "t4"):
            rec = self.read_images_record(task)
            removed_across_all.extend(r["id"] for r in rec["removed_images"])
        self.assertEqual(
            sorted(removed_across_all),
            ["img_shared", "img_t1", "img_t2", "img_t3", "img_t4", "img_unowned_layer"],
            "each non-baseline image must be removed once across the 4 concurrent task prunes",
        )


if __name__ == "__main__":
    unittest.main()
