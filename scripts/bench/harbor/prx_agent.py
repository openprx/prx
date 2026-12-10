"""Harbor installed-agent adapter (version pinned in pins.py); accounting lives in record.py.

The provider key never enters the task container. The adapter runs
key_proxy.KeyProxy on the host for one trial and the container profile holds
the proxy URL plus a per-trial token: a `custom:https://` provider is renamed
to the proxy URL, and a built-in provider in BUILTIN_UPSTREAMS keeps its name
(and so its catalog entry) and gets the proxy URL as the root `api_url`. A
plain `custom:http://` provider is the unpaid smoke endpoint: it is reached
directly and also receives a throwaway token, never the key file content.

PRX is configured in the container by `prx init ... --from-env`: the
credential (the per-trial proxy token, or nothing for a login-based or mock
provider) travels only in the environment of that one exec. The rest of the
profile is a credential-free `config.d` fragment.
"""
import asyncio
import ipaddress
import logging
import math
import os
import secrets
import sqlite3
import stat
from pathlib import Path
import shlex
import tempfile

from harbor.agents.installed.base import BaseInstalledAgent

from key_proxy import CONTAINER_HOST, holds_key, open_proxy, primary_ipv4
from profile import check, identity, load_profile, read_bounded, render
import pins
import trajectory
from record import AGENT_KEYS, CLEANUP_RESERVE_SEC, agent_metadata, build_agent, endpoint, sha256, unavailable, per_attempt_models

CONFIG_DIR = "/opt/prx-bench"
CRED_ENV = "PRX_BENCH_CRED"
TASK_WORKDIR = "/app"
LOG_DIR = "/logs/agent"
ADAPTER_NOTES = "prx-adapter-notes.txt"
# PRX loads only the managed config.d file names (SPLIT_FILE_LAYOUT in
# src/config/files.rs) and skips any other name with a warning, which drops the
# whole profile (api_url, compaction, limits). `prx init` leaves cost.toml
# empty or comment-only, and the loader deep-merges whatever keys a managed
# fragment holds over config.toml.
PROFILE_FRAGMENT = "cost.toml"
TRANSCRIPT_FILE = CONFIG_DIR + "/transcript.json"
# Freeze parents before discovery so children cannot escape by reparenting.
# The caller also enforces a ten-second exec deadline.
KILL_PRX = r"""
exe=${PRX_EXE:-/usr/local/bin/prx}
pids=" "
for path in /proc/[0-9]*; do
    if [ "$(readlink "$path/exe" 2>/dev/null)" = "$exe" ]; then
        pid=${path#/proc/}
        kill -STOP "$pid" 2>/dev/null || true
        pids="$pids$pid "
    fi
done
roots=$pids
pass=0
while [ "$pass" -lt 32 ]; do
    added=0
    tree=$(awk '{sub(/.*\) /, ""); print FILENAME, $2}' /proc/[0-9]*/stat 2>/dev/null)
    while read -r path parent; do
        pid=${path#/proc/}; pid=${pid%/stat}
        case "$pids" in *" $pid "*) continue ;; esac
        case "$pids" in
            *" $parent "*)
                kill -STOP "$pid" 2>/dev/null || true
                pids="$pids$pid "
                added=1 ;;
        esac
    done <<EOF
$tree
EOF
    [ "$added" = 1 ] || break
    pass=$((pass + 1))
done
for pid in $pids; do
    case "$roots" in *" $pid "*) continue ;; esac
    # A negative pid kills a group only when this pid leads that group.
    kill -KILL -- "-$pid" 2>/dev/null || true
    kill -KILL "$pid" 2>/dev/null || true
done
for pid in $roots; do
    kill -KILL -- "-$pid" 2>/dev/null || true
    kill -KILL "$pid" 2>/dev/null || true
done
true
"""


def read_key_file(path):
    path = Path(path)
    if path.parent != Path("/opt/ops/bench/secrets"):
        raise ValueError("key_file must be under /opt/ops/bench/secrets/")
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(descriptor, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o600 or info.st_uid != os.getuid():
            raise ValueError("key_file must be owner-only (0600)")
        key = stream.read(65537)
    if len(key) > 65536 or not key.strip():
        raise ValueError("invalid key_file")
    return key.decode().strip()


# Built-in providers whose endpoint PRX lets the root `api_url` replace, with
# the fixed upstream the proxy forwards to. Keep in step with the factory arm
# in src/providers/mod.rs.
KIMI_CODE = "https://api.kimi.com/coding/v1"
BUILTIN_UPSTREAMS = {"kimi-code": KIMI_CODE, "kimi_coding": KIMI_CODE, "kimi_for_coding": KIMI_CODE}


def require_proxy_route(provider):
    # Any other built-in provider has a fixed base URL in PRX, so the key
    # would have to enter the container. Fail closed instead.
    if not provider.startswith("custom:") and provider not in BUILTIN_UPSTREAMS:
        raise ValueError("this built-in provider cannot use the host key proxy; "
                         "pass provider=custom:https://<provider base URL>")


class PrxAgent(BaseInstalledAgent):
    def __init__(self, *args, binary_path, binary_sha256, git_sha, agent_timeout_sec, key_file=None,
                 profile, proxy_bind=None, proxy_peers=None, block_hosts="", **kwargs):
        self.key_file = Path(key_file) if key_file else None
        self.binary_path = Path(binary_path)
        self.binary_sha256 = str(binary_sha256)
        self.git_sha = str(git_sha)
        self.agent_timeout_sec = float(agent_timeout_sec)
        if not math.isfinite(self.agent_timeout_sec) or self.agent_timeout_sec <= CLEANUP_RESERVE_SEC:
            raise ValueError(f"agent_timeout_sec must exceed the {CLEANUP_RESERVE_SEC} second cleanup reserve")
        self.profile = load_profile(profile)
        self.temperature = self.profile.get("temperature")
        self.prices = self.profile["prices"]
        self.provider_override = None
        self.proxy_bind = proxy_bind
        # Optional comma-separated source networks; unset leaves the token as the only gate.
        self.proxy_peers = proxy_peers
        self.block_hosts = [h for h in str(block_hosts).split(",") if h]
        super().__init__(*args, **kwargs)
        self.provider, self.model = self.profile["provider"], self.profile["model"]
        self.model_name = f"{self.provider}/{self.model}"
        if self.profile["proxy"] == "key":
            if self.key_file is None:
                raise ValueError("this profile needs a key_file")
            require_proxy_route(self.provider)
        self._metadata = {key: unavailable("agent did not produce metadata") for key in AGENT_KEYS}

    @staticmethod
    def name():
        return "prx"

    def get_version_command(self):
        return "prx --version"

    async def install(self, environment):
        if sha256(read_bounded(self.binary_path, 256 * 1024 * 1024)) != self.binary_sha256:
            raise ValueError("binary sha256 mismatch")
        await environment.upload_file(self.binary_path, "/usr/local/bin/prx")
        result = await environment.exec(command="chmod 0755 /usr/local/bin/prx", user="root", timeout_sec=30)
        if result.return_code != 0:
            raise RuntimeError("cannot install PRX binary")
        version = await environment.exec(command="prx --version", timeout_sec=30)
        if version.return_code != 0 or not version.stdout:
            raise RuntimeError("cannot read installed PRX version")
        self._version = version.stdout.strip()
        await self._block_hosts(environment)

    async def _note(self, environment, line):
        """Best-effort evidence line in the trial's agent log directory (downloaded with the trial)."""
        text = shlex.quote(line + "\n")
        try:
            await environment.exec(command=f"mkdir -p {LOG_DIR} && printf '%s' {text} >> {LOG_DIR}/{ADAPTER_NOTES}",
                                   user="root", timeout_sec=15)
        except Exception:
            logging.getLogger("prx_bench.adapter").warning("adapter note not written")

    async def _block_hosts(self, environment):
        """Best-effort name block: map each listed host to an unroutable address in /etc/hosts."""
        if not self.block_hosts:
            await self._note(environment, "block_hosts: none configured")
            return
        lines = "".join(f"0.0.0.0 {h}\n::  {h}\n" for h in self.block_hosts)
        result = await environment.exec(command=f"printf '%s' {shlex.quote(lines)} >> /etc/hosts",
                                        user="root", timeout_sec=30)
        await self._note(environment, f"block_hosts: {','.join(self.block_hosts)} exit={result.return_code}")
        if result.return_code != 0:
            raise RuntimeError("cannot apply the host block")

    async def _map_proxy_host(self, environment, address):
        """Make CONTAINER_HOST resolve to the proxy's address when the runtime does not provide it."""
        address = str(ipaddress.ip_address(address))
        host = shlex.quote(CONTAINER_HOST)
        known = await environment.exec(command=f"getent hosts {host} >/dev/null 2>&1", user="root", timeout_sec=15)
        if known.return_code == 0:
            await self._note(environment, f"proxy_host: {CONTAINER_HOST} resolves natively, no entry written")
            return
        result = await environment.exec(command=f"printf '%s\\n' {shlex.quote(address + ' ' + CONTAINER_HOST)} >> /etc/hosts",
                                        user="root", timeout_sec=30)
        await self._note(environment, f"proxy_host: {CONTAINER_HOST} -> {address} exit={result.return_code}")
        if result.return_code != 0:
            raise RuntimeError(f"cannot map {CONTAINER_HOST} in the task container; "
                               "the trial cannot reach the key proxy")

    async def run(self, instruction, environment, context):
        # Keep context empty: Harbor invokes populate_context_post_run after log download.
        del context
        self._instruction = instruction
        key = read_key_file(self.key_file) if self.profile["proxy"] == "key" else None
        proxy = None
        api_url = None
        container_provider = self.provider
        if key is None:
            pass
        elif self.provider in BUILTIN_UPSTREAMS:
            proxy = await self._proxy(BUILTIN_UPSTREAMS[self.provider], key)
            api_url = proxy.container_base_url()
        elif self.provider.startswith("custom:https://"):
            proxy = await self._proxy(self.provider[7:], key)
            container_provider = "custom:" + proxy.container_base_url()
        try:
            if proxy is not None:
                proxy.start()
            await self._trial(instruction, environment, key, proxy, container_provider, api_url)
        finally:
            # Synchronous on purpose: cancellation cannot skip it. A handler
            # that outlives stop() could still spend, so the trial fails.
            if proxy is not None and not proxy.stop():
                raise RuntimeError("key proxy did not stop cleanly")

    async def _proxy(self, upstream, key):
        # DNS runs off the event loop under a startup deadline; failure here
        # fails the trial before anything is started.
        peers = [peer for peer in str(self.proxy_peers).split(",") if peer.strip()] if self.proxy_peers else None
        return await open_proxy(upstream, key, self.proxy_bind or primary_ipv4(), allowed_peers=peers)

    async def _trial(self, instruction, environment, key, proxy, container_provider, api_url):
        # Only the proxy token (or a throwaway for a plain smoke endpoint) ever reaches the container.
        if proxy is not None:
            credential = proxy.token
        elif self.profile["proxy"] == "key" or container_provider.startswith("custom:"):
            credential = secrets.token_urlsafe(32)
        else:
            credential = None   # login-based or mock provider: no credential is passed
        with tempfile.TemporaryDirectory(prefix="prx-bench-profile-") as directory:
            path = Path(directory) / "bench.toml"
            override = container_provider if container_provider.startswith("custom:") else None
            profile_text = render(path, self.profile, self.prices, override, api_url)
            values = check(path)
        # The per-trial proxy URL is covered by the canonical hash, not the record.
        values.pop("api_url", None)
        if key is not None and holds_key(profile_text.encode(), key):
            raise RuntimeError("refusing to upload a profile that contains the provider key")
        # Hash a canonical profile: the port changes every trial.
        canonical = profile_text
        if proxy is not None:
            canonical = canonical.replace(f"{CONTAINER_HOST}:{proxy.address[1]}", f"{CONTAINER_HOST}:<per-trial-port>")
        self._metadata = agent_metadata(values, self.provider, self.model, self.prices,
            self.temperature, self.git_sha, self.binary_sha256, canonical,
            instruction, self.version(), self.agent_timeout_sec, settlement=container_provider)
        self._metadata["workdir"] = TASK_WORKDIR
        self._metadata["container_config_key_scan"] = unavailable("not run")
        setup = await environment.exec(
            command="test ! -e /opt/prx-bench && mkdir -p /opt/prx-bench /logs/agent && chown root:root /opt/prx-bench && chmod 0700 /opt/prx-bench",
            user="root", timeout_sec=30)
        if setup.return_code != 0:
            raise RuntimeError("cannot create private config directory")
        if proxy is not None:
            bound = proxy.address[0]
            await self._map_proxy_host(environment, primary_ipv4() if bound in ("0.0.0.0", "::") else bound)
        try:
            init = (f"env -u PRX_BENCH_API_KEY prx --config-dir {CONFIG_DIR} init --force "
                    f"--provider {shlex.quote(container_provider)} --model {shlex.quote(self.model)}"
                    + (" --native-tools" if self.profile["native_tools"] else "")
                    + (f" --from-env {CRED_ENV}" if credential is not None else "")
                    + " >/dev/null 2>&1")
            made = await environment.exec(command=init, user="root", timeout_sec=60,
                                          **({"env": {CRED_ENV: credential}} if credential is not None else {}))
            if made.return_code != 0:
                raise RuntimeError("cannot initialise PRX in the container")
            await environment.exec(command=f"mkdir -p {CONFIG_DIR}/config.d", user="root", timeout_sec=10)
            await self._upload_config_text(environment, content=profile_text,
                                           remote_path=f"{CONFIG_DIR}/config.d/{PROFILE_FRAGMENT}", filename=PROFILE_FRAGMENT)
            await self._upload_auth_files(environment)
            locked = await environment.exec(
                command=f"chown -R root:root {CONFIG_DIR} && chmod -R go-rwx {CONFIG_DIR}",
                user="root", timeout_sec=30)
            if locked.return_code != 0:
                raise RuntimeError("cannot secure private config")
            seconds = self.agent_timeout_sec - CLEANUP_RESERVE_SEC
            host = shlex.quote(CONTAINER_HOST if proxy is not None else endpoint(container_provider))
            no_proxy = f"NO_PROXY={host} no_proxy={host} "
            temperature = "" if self.temperature is None else f"-t {self.temperature:g} "
            command = (f"env -u PRX_BENCH_API_KEY {no_proxy}prx --config-dir {CONFIG_DIR} "
                       f"chat {temperature}--save --workdir {TASK_WORKDIR} --message {shlex.quote(instruction)} "
                       f">{LOG_DIR}/prx-stdout.txt 2>{LOG_DIR}/prx-stderr.txt; "
                       f"code=$?; printf '%s\\n' \"$code\" >{LOG_DIR}/prx-exit-code")
            try:
                await environment.exec(command=command, user="root", timeout_sec=seconds)
            except (TimeoutError, asyncio.TimeoutError):
                await environment.exec(command=KILL_PRX, user="root", timeout_sec=10)
                await environment.exec(command=f"printf '124\\n' >{LOG_DIR}/prx-exit-code", timeout_sec=5)
            except RuntimeError as error:
                # Harbor 0.25 DockerEnvironment translates its asyncio timeout.
                if not str(error).startswith("Command timed out after "):
                    raise
                await environment.exec(command=KILL_PRX, user="root", timeout_sec=10)
                await environment.exec(command=f"printf '124\\n' >{LOG_DIR}/prx-exit-code", timeout_sec=5)
        finally:
            proxy_stopped = proxy is None or proxy.stop()
            leaked = False
            try:
                await environment.exec(command=KILL_PRX, user="root", timeout_sec=10)
                try:
                    leaked = key is not None and await asyncio.wait_for(self._config_holds_key(environment, key), timeout=15)
                    self._metadata["container_config_key_scan"] = "leak" if leaked else "clean"
                except (ValueError, OSError, asyncio.TimeoutError, RuntimeError, sqlite3.Error) as error:
                    self._metadata["container_config_key_scan"] = unavailable(f"config unreadable: {type(error).__name__}")
                    logging.getLogger("prx_bench.adapter").warning("container config key scan did not run")
                await asyncio.wait_for(self._collect(environment), timeout=30)
            except (sqlite3.Error, ValueError, KeyError, TypeError, OSError, asyncio.TimeoutError, RuntimeError) as error:
                self._metadata["per_attempt_models"] = unavailable(f"per-attempt ledger unreadable: {type(error).__name__}")
            finally:
                await asyncio.shield(environment.exec(command="rm -rf /opt/prx-bench", user="root", timeout_sec=5))
            if not proxy_stopped:
                raise RuntimeError("key proxy did not stop cleanly")
            if leaked:
                raise RuntimeError("credential leak in container config")

    async def _upload_auth_files(self, environment):
        """Hand over the operator's existing login store (named in the profile); never read here."""
        source = self.profile.get("auth_source_dir")
        for name in self.profile.get("auth_files", []) if source else []:
            if Path(name).name != name:
                raise ValueError("auth_files must be plain file names")
            await environment.upload_file(Path(source) / name, f"{CONFIG_DIR}/{name}")

    async def _config_holds_key(self, environment, key):
        """Download the container-side config after the trial and scan it on the host."""
        with tempfile.TemporaryDirectory(prefix="prx-bench-scan-") as directory:
            local = Path(directory) / "config.toml"
            await environment.download_file(CONFIG_DIR + "/config.toml", str(local))
            return holds_key(read_bounded(local), key)

    async def _collect(self, environment):
        await self._collect_transcript(environment)
        await environment.exec(
            command=(f"test ! -f {CONFIG_DIR}/workspace/state/costs.jsonl || "
                     f"cp {CONFIG_DIR}/workspace/state/costs.jsonl {LOG_DIR}/costs.jsonl; "
                     f"env -u PRX_BENCH_API_KEY prx --config-dir {CONFIG_DIR} cost --json "
                     f">{LOG_DIR}/prx-cost.json 2>/dev/null || rm -f {LOG_DIR}/prx-cost.json"),
            user="root", timeout_sec=15)
        with tempfile.TemporaryDirectory(prefix="prx-bench-events-") as directory:
            database = Path(directory) / "brain.db"
            for suffix in ("", "-wal"):
                remote = CONFIG_DIR + "/workspace/memory/brain.db" + suffix
                exists = await environment.exec(command=f"test -f {remote} && test $(wc -c < {remote}) -le 67108864", user="root", timeout_sec=5)
                if exists.return_code == 0:
                    await asyncio.wait_for(environment.download_file(remote, str(database) + suffix), timeout=10)
            self._metadata["per_attempt_models"] = per_attempt_models(database, self.git_sha)
            self._session = trajectory.read_session(database)

    async def _collect_transcript(self, environment):
        """Export the trial's stored transcript inside the container and read it on the host.

        Leaves `_transcript` None when the export fails (an older binary) or is
        unreadable, so the trajectory falls back to the saved chat session.
        """
        self._transcript = None
        exported = await environment.exec(
            command=(f"env -u PRX_BENCH_API_KEY prx --config-dir {CONFIG_DIR} chat --transcript last "
                     f">{TRANSCRIPT_FILE} 2>{LOG_DIR}/prx-transcript-stderr.txt "
                     f"&& test $(wc -c < {TRANSCRIPT_FILE}) -le {trajectory.MAX_SESSION} "
                     f"|| {{ rm -f {TRANSCRIPT_FILE}; exit 1; }}"),
            user="root", timeout_sec=10)
        if exported.return_code != 0:
            return
        with tempfile.TemporaryDirectory(prefix="prx-bench-transcript-") as directory:
            local = Path(directory) / "transcript.json"
            await asyncio.wait_for(environment.download_file(TRANSCRIPT_FILE, str(local)), timeout=5)
            self._transcript = trajectory.read_transcript(local)
        if self._transcript is not None:
            self._metadata["transcript_totals"] = self._transcript.get("totals") or {}

    def write_trajectory(self, agent):
        logs = Path(self.logs_dir)
        stdout = (logs / "prx-stdout.txt").read_text(errors="replace") if (logs / "prx-stdout.txt").is_file() else ""
        rows = agent.get("costs_rows")
        document = trajectory.build(getattr(self, "_session", None), agent_name="prx",
                                    version=str(agent.get("version") or ""), model=self.model,
                                    instruction=getattr(self, "_instruction", ""), stdout=stdout,
                                    costs_rows=rows, session_id=logs.parent.name,
                                    transcript=getattr(self, "_transcript", None))
        trajectory.write(logs / "trajectory.json", document)

    def populate_context_post_run(self, context):
        agent = build_agent(self.logs_dir, self._metadata)
        try:
            self.write_trajectory(agent)
        except (ValueError, OSError, KeyError, TypeError):
            logging.getLogger("prx_bench.adapter").warning("trajectory not written")
        totals = agent["usage"]
        if totals.get("status") != "unavailable":
            context.n_input_tokens = totals["uncached_input"] + totals["cache_read"] + totals["cache_write"]
            context.n_cache_tokens = totals["cache_read"]
            context.n_output_tokens = totals["output"]
            # A killed trial's usage comes from the transcript and has no settled cost.
            if isinstance(totals["cost_usd"], (int, float)):
                context.cost_usd = totals["cost_usd"]
        context.metadata = {**(context.metadata or {}), "prx_trial_agent": agent}
