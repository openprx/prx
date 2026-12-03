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
    """Stateful stand-in for the container CLI: images by ID, containers as (id, name, image id)."""

    def __init__(self, images, containers):
        self.images, self.containers, self.calls = dict(images), list(containers), []

    def __call__(self, command):
        self.calls.append(command[1:])
        verb = command[1]
        if verb == "images":
            return 0, "\n".join(self.images) + "\n"
        if verb == "ps":
            if "{{.ImageID}}" in command[-1]:
                return 0, "".join(f"{c} {n} {i}\n" for c, n, i in self.containers)
            return 0, "".join(f"{c} {n}\n" for c, n, _ in self.containers)
        if verb == "image":
            size = self.images.get(command[-1])
            return (0, f"{size}\n") if size is not None else (1, "")
        if verb == "rm":
            self.containers = [c for c in self.containers if c[0] != command[-1]]
            return 0, ""
        if verb == "rmi":
            iid = command[-1]
            if iid not in self.images or any(c[2] == iid for c in self.containers):
                return 1, ""
            del self.images[iid]
            return 0, ""
        return 1, ""


class DiskGuardTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        make_dataset(self.root / "ds", ["t1", "t2"])
        self.logs = []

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
        record = json.loads((self.root / "run" / "results" / "t1__images.json").read_text())
        self.assertEqual(sorted(r["id"] for r in record["removed_images"]), ["ccc", "ddd"])
        self.assertEqual(record["removed_containers"], ["c1"])
        self.assertEqual(record["bytes_freed"], 958)
        self.assertEqual(sorted(podman.images), ["aaa", "bbb"])
        self.assertEqual(podman.containers, [("c2", "other__y__env-main-1", "bbb")])
        self.assertIn("2 image(s)", self.logs[-1])

    def test_image_used_by_another_task_is_kept(self):
        podman = FakePodman({"aaa": 1}, [])
        guard = self.guard(podman)
        guard.start("t1")
        podman.images.update({"new1": 5, "shared": 7})
        podman.containers = [("c9", "t2__z__env-main-1", "shared")]
        guard.finish("t1")
        self.assertEqual(sorted(podman.images), ["aaa", "shared"])
        record = json.loads((self.root / "run" / "results" / "t1__images.json").read_text())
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


if __name__ == "__main__":
    unittest.main()
