"""The one place that pins what a benchmark run is measured against."""

# Dataset: Terminal-Bench 4.1 from the Harbor registry. Change all three
# together and re-run the oracle gate (see README.md).
DATASET_NAME = "terminal-bench/terminal-bench"
DATASET_VERSION = "4.1.0"
# sha256 over the sorted "<task>:<sha256 of task.toml>" lines of the exported
# dataset, as printed by `run_bench.py --print-digest`. Empty until an
# operator has exported the dataset once and checked it against the
# submission CI; a real run refuses an empty pin unless --allow-unpinned.
DATASET_DIGEST = ""
# Harbor release the adapter was written and proven against. The runner
# refuses to start another version.
HARBOR_VERSION = "0.25.0"

TRIALS_DEFAULT = 5          # the leaderboard rules require at least 5 trials per task
CONCURRENCY_DEFAULT = 2

# Names the rules say the agent must not reach: the benchmark website and its
# GitHub repositories. A hostname cannot name one repository, so the GitHub
# group blocks the whole host (see README, "Network block").
SITE_HOSTS = ("tbench.ai", "www.tbench.ai")
GITHUB_HOSTS = ("github.com", "www.github.com", "raw.githubusercontent.com", "codeload.github.com")
