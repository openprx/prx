"""Exercise adapter calls without installing Harbor in the unittest environment."""
import asyncio
import functools
import importlib.util
import json
import os
import shutil
import signal
import socket
import subprocess
import time
from pathlib import Path
import sqlite3
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

import key_proxy
from record import AGENT_KEYS, build_agent, finalize, unavailable, write


base = ModuleType('harbor.agents.installed.base')
base.BaseInstalledAgent = object
spec = importlib.util.spec_from_file_location('prx_agent_under_test', Path(__file__).with_name('prx_agent.py'))
adapter = importlib.util.module_from_spec(spec)
with patch.dict(sys.modules, {'harbor.agents.installed.base': base}):
    spec.loader.exec_module(adapter)


def deadline(seconds):
    """Fail an async test that hangs instead of waiting for the CI job timeout."""
    def wrap(test):
        @functools.wraps(test)
        async def bounded(self):
            await asyncio.wait_for(test(self), timeout=seconds)
        return bounded
    return wrap


def profile_for(agent, proxy):
    return {'provider': agent.provider, 'model': agent.model, 'native_tools': True, 'context_window': 64000,
            'prices': dict.fromkeys(('input', 'output', 'cache_read', 'cache_write'), 0), 'proxy': proxy}


class FakeEnvironment:
    def __init__(self, mode):
        self.calls = []
        self.mode = mode
        self.uploads = []

    async def exec(self, **kwargs):
        self.calls.append(kwargs)
        command = kwargs['command']
        if ' chat ' in command:
            if self.mode == 'timeout':
                raise asyncio.TimeoutError()
            if self.mode == 'runtime_timeout':
                raise RuntimeError('Command timed out after 30 seconds')
        return SimpleNamespace(return_code=0)

    async def download_file(self, remote, local):
        if self.mode == 'download_timeout':
            raise asyncio.TimeoutError()
        if self.mode == 'sqlite_error':
            raise sqlite3.OperationalError('fixture interrupted')
        if self.mode == 'transcript' and remote.endswith('/transcript.json'):
            Path(local).write_text(json.dumps(TRANSCRIPT))
            return
        Path(local).write_bytes(b'invalid database')


TRANSCRIPT = {'schema_version': 1, 'session_key': 'chat:terminal:local-user:s1', 'runs': [{
    'run_id': 'r1', 'started_at': 't0', 'status': 'interrupted', 'model': 'model', 'steps': [
        {'index': 0, 'timestamp': 't0', 'role': 'user', 'text': 'do it'},
        {'index': 1, 'timestamp': 't1', 'role': 'assistant', 'usage': {'input_tokens': 9, 'output_tokens': 2},
         'tool_calls': [{'call_id': 'c1', 'tool': 'shell', 'arguments': {'command': 'ls'}}]},
        {'index': 2, 'timestamp': 't2', 'role': 'tool', 'call_id': 'c1', 'tool': 'shell', 'status': 'ok',
         'executed': True, 'output': 'a.txt', 'output_bytes': 5, 'output_source': 'inline'}]}],
    'totals': {'steps': 3, 'requests': 1, 'input_tokens': 9, 'output_tokens': 2}}


class AdapterTests(unittest.IsolatedAsyncioTestCase):
    async def test_exec_calls_never_contain_secret_and_cleanup_always_runs(self):
        secret = 'prx-fixture-secret-not-exported'
        for mode in ('normal', 'timeout', 'runtime_timeout', 'download_timeout', 'sqlite_error'):
            with self.subTest(mode=mode):
                agent = object.__new__(adapter.PrxAgent)
                agent.key_file = Path('/opt/ops/bench/secrets/fixture')
                agent.model_name = 'prx/model'
                agent.provider_override = 'custom:http://host.containers.internal:1234/v1'
                agent.provider = agent.provider_override
                agent.proxy_bind = None
                agent.proxy_peers = None
                agent.model = 'model'
                agent.prices = dict.fromkeys(('input', 'output', 'cache_read', 'cache_write'), 0)
                agent.profile = profile_for(agent, 'none')
                agent.block_hosts = []
                agent.temperature = None
                agent.git_sha = 'sha'
                agent.binary_sha256 = 'binary'
                agent.agent_timeout_sec = 120
                agent.version = lambda: 'prx fixture'
                agent._metadata = {k: unavailable('not produced') for k in AGENT_KEYS}
                environment = FakeEnvironment(mode)

                async def upload(environment, **kwargs):
                    environment.uploads.append(kwargs)

                agent._upload_config_text = upload
                with patch.object(adapter, 'read_key_file', return_value=secret):
                    await agent.run('fixture instruction', environment, None)
                calls = json.dumps(environment.calls)
                self.assertNotIn(secret, calls)
                self.assertNotIn(secret[:8], calls)
                envs = [call['env'] for call in environment.calls if 'env' in call]
                self.assertEqual([list(e) for e in envs], [['PRX_BENCH_CRED']], 'only the init exec carries a credential')
                self.assertNotIn(secret, json.dumps(envs))
                init = next(c['command'] for c in environment.calls if ' init ' in c['command'])
                self.assertIn('--from-env PRX_BENCH_CRED', init)
                self.assertIn('--native-tools', init)
                self.assertNotIn(envs[0]['PRX_BENCH_CRED'], json.dumps([c['command'] for c in environment.calls]))
                self.assertEqual(environment.uploads[0]['remote_path'], '/opt/prx-bench/config.d/cost.toml',
                                 'the profile must be a managed config.d fragment or PRX skips it')
                self.assertNotIn(secret, environment.uploads[0]['content'])
                self.assertNotIn(secret[:8], environment.uploads[0]['content'])
                self.assertEqual(environment.calls[-1]['command'], 'rm -rf /opt/prx-bench')
                commands = [call['command'] for call in environment.calls]
                self.assertIn(adapter.KILL_PRX, commands)
                self.assertEqual(agent._metadata['per_attempt_models']['status'], 'unavailable')
                invocation = next(c for c in commands if ' chat ' in c)
                self.assertEqual(invocation,
                    "env -u PRX_BENCH_API_KEY NO_PROXY=host.containers.internal "
                    "no_proxy=host.containers.internal prx --config-dir /opt/prx-bench "
                    "chat --save --workdir /app --message 'fixture instruction' "
                    ">/logs/agent/prx-stdout.txt 2>/logs/agent/prx-stderr.txt; "
                    "code=$?; printf '%s\\n' \"$code\" >/logs/agent/prx-exit-code",
                    'adapter must launch the task in /app with the expected arguments')
                with tempfile.TemporaryDirectory() as directory:
                    trial = Path(directory)
                    task = trial / 'task'
                    task.mkdir()
                    (task / 'task.toml').write_text('[environment]\n')
                    write(trial / 'config.json', {'task': {'path': str(task)}})
                    write(trial / 'result.json', {'id': 'trial-fixture', 'started_at': '2026-11-13T00:00:00Z'})
                    build_agent(trial / 'agent', agent._metadata)
                    finalize(trial)
                    record = json.loads((trial / 'agent/prx-trial.json').read_text())
                    self.assertEqual(record['workdir'], '/app',
                                     'trial record must preserve the workdir used by the adapter')
                self.assertNotIn('timeout -k', invocation)
                self.assertNotIn('command -v timeout', commands)
                execution = next(c for c in environment.calls if ' chat ' in c['command'])
                self.assertEqual(execution['timeout_sec'], 60)
                self.assertEqual(agent._metadata['agent_exec_timeout_sec'], 60)
                export = next(c for c in environment.calls if ' --transcript ' in c['command'])
                self.assertIn('chat --transcript last >/opt/prx-bench/transcript.json', export['command'])
                self.assertEqual(export['timeout_sec'], 10)
                self.assertIsNone(agent._transcript, 'an unreadable export leaves the snapshot fallback')
                self.assertTrue(all(c['timeout_sec'] == 10 for c in environment.calls if c['command'] == adapter.KILL_PRX))

    @deadline(60)
    async def test_transcript_export_feeds_trajectory_and_killed_usage(self):
        agent = self.proxied_agent()
        agent.logs_dir = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, agent.logs_dir)
        environment = FakeEnvironment('transcript')
        await agent._collect_transcript(environment)
        self.assertEqual(agent._transcript['runs'][0]['run_id'], 'r1')
        self.assertEqual(agent._metadata['transcript_totals']['input_tokens'], 9)
        (Path(agent.logs_dir) / 'prx-exit-code').write_text('124')
        built = build_agent(agent.logs_dir, agent._metadata)
        self.assertEqual(built['usage']['uncached_input'], 9)
        self.assertEqual(built['usage']['cost_usd'], unavailable('killed_before_settlement'))
        agent._instruction = 'do it'
        agent.write_trajectory(built)
        document = json.loads((Path(agent.logs_dir) / 'trajectory.json').read_text())
        self.assertEqual(document['extra']['fidelity'], 'transcript_export')
        self.assertEqual(document['steps'][1]['observation']['results'][0]['content'], 'a.txt')
        self.assertEqual(document['final_metrics']['total_prompt_tokens'], 9)
        context = SimpleNamespace(metadata=None)
        agent.populate_context_post_run(context)
        self.assertEqual(context.n_input_tokens, 9)
        self.assertFalse(hasattr(context, 'cost_usd'), 'an unsettled trial reports no cost')

    async def test_failed_transcript_export_is_not_downloaded(self):
        agent = self.proxied_agent()
        environment = FakeEnvironment('transcript')
        plain_exec = environment.exec

        async def failing_export(**kwargs):
            result = await plain_exec(**kwargs)
            return SimpleNamespace(return_code=1) if ' --transcript ' in kwargs['command'] else result

        environment.exec = failing_export
        await agent._collect_transcript(environment)
        self.assertIsNone(agent._transcript)
        self.assertNotIn('transcript_totals', agent._metadata)

    def proxied_agent(self):
        agent = object.__new__(adapter.PrxAgent)
        agent.key_file = Path('/opt/ops/bench/secrets/fixture')
        agent.model_name = 'prx/model'
        agent.provider_override = 'custom:https://api.example.test/v1'
        agent.provider = agent.provider_override
        agent.proxy_bind = '127.0.0.1'
        agent.proxy_peers = '127.0.0.0/8'
        agent.model = 'model'
        agent.prices = dict.fromkeys(('input', 'output', 'cache_read', 'cache_write'), 0)
        agent.profile = profile_for(agent, 'key')
        agent.block_hosts = []
        agent.temperature = None
        agent.git_sha = 'sha'
        agent.binary_sha256 = 'binary'
        agent.agent_timeout_sec = 120
        agent.version = lambda: 'prx fixture'
        agent._metadata = {k: unavailable('not produced') for k in AGENT_KEYS}

        async def upload(environment, **kwargs):
            environment.uploads.append(kwargs)

        agent._upload_config_text = upload
        # No DNS in unit tests: the upstream is never contacted.
        resolved = patch.object(key_proxy, 'resolve', return_value=[(socket.AF_INET, ('127.0.0.1', 9))])
        resolved.start()
        self.addCleanup(resolved.stop)
        return agent

    @deadline(60)
    async def test_https_provider_runs_behind_per_trial_proxy_that_dies_with_the_trial(self):
        secret = 'prx-fixture-secret-not-exported'
        hashes = set()
        for mode in ('normal', 'timeout', 'runtime_timeout', 'download_timeout'):
            with self.subTest(mode=mode):
                agent = self.proxied_agent()
                environment = FakeEnvironment(mode)
                reachable = []
                plain_exec = environment.exec

                async def exec_and_probe(plain_exec=plain_exec, environment=environment, reachable=reachable, **kwargs):
                    if ' chat ' in kwargs['command']:
                        port = int(environment.uploads[0]['content'].split('host.containers.internal:')[1].split('/')[0])
                        socket.create_connection(('127.0.0.1', port), timeout=2).close()
                        reachable.append(port)
                    return await plain_exec(**kwargs)

                environment.exec = exec_and_probe
                with patch.object(adapter, 'read_key_file', return_value=secret):
                    await agent.run('fixture instruction', environment, None)
                content = environment.uploads[0]['content']
                self.assertNotIn(secret, content)
                self.assertNotIn(secret[:8], content)
                self.assertNotIn('api.example.test', content, 'container must only know the proxy')
                (port,) = reachable
                container_provider = f'custom:http://host.containers.internal:{port}/v1'
                self.assertIn(json.dumps(container_provider), content)
                with self.assertRaises(OSError, msg='proxy must be stopped after the trial'):
                    socket.create_connection(('127.0.0.1', port), timeout=2).close()
                self.assertEqual(agent._metadata['provider'], 'api.example.test')
                self.assertEqual(agent._metadata['settlement_provider'], container_provider)
                expected = unavailable('config unreadable: TimeoutError') if mode == 'download_timeout' else 'clean'
                self.assertEqual(agent._metadata['container_config_key_scan'], expected)
                self.assertEqual(environment.calls[-1]['command'], 'rm -rf /opt/prx-bench')
                hashes.add(agent._metadata['profile_sha256'])
        self.assertEqual(len(hashes), 1, 'profile hash must not depend on the per-trial token or port')

    @deadline(60)
    async def test_key_found_in_container_config_after_trial_fails_the_trial(self):
        secret = 'prx-fixture-secret-not-exported'
        for leaked in (secret, secret[:8]):
            with self.subTest(leaked=leaked):
                agent = self.proxied_agent()
                environment = FakeEnvironment('normal')

                async def download(remote, local, leaked=leaked):
                    Path(local).write_text(f'api_key = "{leaked}"\n' if remote.endswith('config.toml') else 'x')

                environment.download_file = download
                with patch.object(adapter, 'read_key_file', return_value=secret):
                    with self.assertRaisesRegex(RuntimeError, 'credential leak in container config'):
                        await agent.run('fixture instruction', environment, None)
                self.assertEqual(agent._metadata['container_config_key_scan'], 'leak')
                self.assertEqual(environment.calls[-1]['command'], 'rm -rf /opt/prx-bench')

    @deadline(60)
    async def test_proxy_that_does_not_stop_cleanly_fails_the_trial(self):
        secret = 'prx-fixture-secret-not-exported'
        real_stop = key_proxy.KeyProxy.stop

        def unclean(proxy, *args):
            real_stop(proxy, *args)
            return False  # as if a handler thread had outlived the join

        for mode in ('normal', 'timeout'):
            with self.subTest(mode=mode):
                agent = self.proxied_agent()
                environment = FakeEnvironment(mode)
                with patch.object(adapter, 'read_key_file', return_value=secret), \
                        patch.object(key_proxy.KeyProxy, 'stop', autospec=True, side_effect=unclean):
                    with self.assertRaisesRegex(RuntimeError, 'key proxy did not stop cleanly'):
                        await agent.run('fixture instruction', environment, None)
                self.assertEqual(environment.calls[-1]['command'], 'rm -rf /opt/prx-bench',
                                 'container cleanup must still run')

    @deadline(60)
    async def test_only_proxyable_providers_are_accepted(self):
        for refused in ('openai', 'anthropic', 'moonshot'):
            with self.subTest(provider=refused), self.assertRaisesRegex(ValueError, 'host key proxy'):
                adapter.require_proxy_route(refused)
        for accepted in ('kimi-code', 'kimi_coding', 'custom:https://api.example.test/v1'):
            adapter.require_proxy_route(accepted)

    @deadline(60)
    async def test_built_in_provider_keeps_its_name_and_gets_the_proxy_as_api_url(self):
        secret = 'prx-fixture-secret-not-exported'
        for mode in ('normal', 'timeout'):
            with self.subTest(mode=mode):
                agent = self.proxied_agent()
                agent.model_name = 'kimi-code/kimi-for-coding'
                agent.provider_override = None
                agent.provider = 'kimi-code'
                agent.model = 'kimi-for-coding'
                agent.profile = profile_for(agent, 'key')
                environment = FakeEnvironment(mode)
                with patch.object(adapter, 'read_key_file', return_value=secret):
                    await agent.run('fixture instruction', environment, None)
                content = environment.uploads[0]['content']
                port = int(content.split('host.containers.internal:')[1].split('/')[0])
                self.assertIn('default_provider = "kimi-code"\n', content)
                self.assertIn(f'api_url = "http://host.containers.internal:{port}/coding/v1"\n', content)
                self.assertNotIn('api.kimi.com', content, 'container must only know the proxy')
                self.assertNotIn('[[providers.models]]', content)
                self.assertNotIn(secret[:8], content)
                with self.assertRaises(OSError, msg='proxy must be stopped after the trial'):
                    socket.create_connection(('127.0.0.1', port), timeout=2).close()
                self.assertEqual(agent._metadata['provider'], 'kimi-code')
                self.assertEqual(agent._metadata['settlement_provider'], 'kimi-code')
                self.assertNotIn('api_url', agent._metadata['profile_values'])
                invocation = next(c['command'] for c in environment.calls if ' chat ' in c['command'])
                self.assertIn('NO_PROXY=host.containers.internal', invocation)
                self.assertEqual(environment.calls[-1]['command'], 'rm -rf /opt/prx-bench')


    async def test_host_block_is_written_to_etc_hosts(self):
        agent = object.__new__(adapter.PrxAgent)
        agent.block_hosts = ['tbench.ai', 'github.com']
        environment = FakeEnvironment('normal')
        await agent._block_hosts(environment)
        command = environment.calls[0]['command']
        self.assertIn('0.0.0.0 tbench.ai', command)
        self.assertIn('github.com', command)
        self.assertTrue(command.endswith('>> /etc/hosts'))

    async def test_host_block_leaves_an_evidence_line(self):
        agent = object.__new__(adapter.PrxAgent)
        for hosts, expected in ((['tbench.ai'], 'block_hosts: tbench.ai exit=0'), ([], 'block_hosts: none configured')):
            agent.block_hosts = hosts
            environment = FakeEnvironment('normal')
            await agent._block_hosts(environment)
            note = environment.calls[-1]['command']
            self.assertIn(expected, note)
            self.assertIn('/logs/agent/prx-adapter-notes.txt', note)

    async def test_proxy_host_is_mapped_only_when_it_does_not_resolve(self):
        agent = object.__new__(adapter.PrxAgent)
        for known, expect_entry in ((0, False), (2, True)):
            environment = FakeEnvironment('normal')
            plain = environment.exec

            async def exec(plain=plain, known=known, **kwargs):
                if kwargs['command'].startswith('getent hosts'):
                    environment.calls.append(kwargs)
                    return SimpleNamespace(return_code=known)
                return await plain(**kwargs)

            environment.exec = exec
            await agent._map_proxy_host(environment, '192.0.2.7')
            commands = [c['command'] for c in environment.calls]
            self.assertIn('getent hosts host.containers.internal >/dev/null 2>&1', commands)
            entries = [c for c in commands if c.endswith('>> /etc/hosts')]
            self.assertEqual(bool(entries), expect_entry)
            if entries:
                self.assertIn('192.0.2.7 host.containers.internal', entries[0])
            self.assertIn('proxy_host:', commands[-1])

    async def test_unwritable_proxy_host_entry_fails_the_trial_early(self):
        agent = object.__new__(adapter.PrxAgent)
        environment = FakeEnvironment('normal')

        async def exec(**kwargs):
            environment.calls.append(kwargs)
            return SimpleNamespace(return_code=1 if 'getent' in kwargs['command'] or '/etc/hosts' in kwargs['command'] else 0)

        environment.exec = exec
        with self.assertRaisesRegex(RuntimeError, 'cannot reach the key proxy'):
            await agent._map_proxy_host(environment, '192.0.2.7')
        self.assertIn('exit=1', environment.calls[-1]['command'])

    @deadline(60)
    async def test_proxy_host_is_mapped_before_init_and_the_first_request(self):
        agent = self.proxied_agent()
        environment = FakeEnvironment('normal')
        with patch.object(adapter, 'read_key_file', return_value='prx-fixture-secret-not-exported'):
            await agent.run('fixture instruction', environment, None)
        commands = [c['command'] for c in environment.calls]
        mapped = next(i for i, c in enumerate(commands) if c.startswith('getent hosts'))
        init = next(i for i, c in enumerate(commands) if ' init ' in c)
        chat = next(i for i, c in enumerate(commands) if ' chat ' in c)
        self.assertLess(mapped, init)
        self.assertLess(init, chat)

    async def test_login_provider_passes_no_credential_and_uploads_named_auth_files(self):
        agent = self.proxied_agent()
        agent.provider, agent.model = 'openai-codex', 'gpt-5.2-codex'
        agent.model_name = 'openai-codex/gpt-5.2-codex'
        agent.provider_override = None
        agent.profile = {**profile_for(agent, 'none'), 'native_tools': False,
                         'auth_source_dir': '/operator/cfg', 'auth_files': ['auth-profiles.json']}
        environment = FakeEnvironment('normal')
        environment.upload_file = lambda src, dst: self._record(environment, src, dst)
        self.sent = []
        await agent.run('fixture instruction', environment, None)
        init = next(c for c in environment.calls if ' init ' in c['command'])
        self.assertNotIn('env', init)
        self.assertNotIn('--from-env', init['command'])
        self.assertNotIn('--native-tools', init['command'])
        self.assertEqual(self.sent, [('/operator/cfg/auth-profiles.json', '/opt/prx-bench/auth-profiles.json')])

    async def _record(self, environment, src, dst):
        self.sent.append((str(src), dst))

    async def test_key_file_rejects_wrong_path_and_mode(self):
        with self.assertRaises(ValueError):
            adapter.read_key_file('/tmp/fixture')
        with tempfile.TemporaryDirectory() as directory:
            key = Path(directory) / 'key'
            key.write_text('fixture-credential')
            # Mock only path validation; fstat still checks the real descriptor.
            with patch.object(adapter, 'Path', side_effect=lambda p: key if str(p).endswith('/key') else key.parent):
                key.chmod(0o644)
                with self.assertRaises(ValueError):
                    adapter.read_key_file('/opt/ops/bench/secrets/key')
                key.chmod(0o600)
                self.assertEqual(adapter.read_key_file('/opt/ops/bench/secrets/key'), 'fixture-credential')


class ProfileFragmentTests(unittest.TestCase):
    def test_profile_fragment_is_a_file_name_prx_loads(self):
        source = Path(__file__).resolve().parents[3] / 'src/config/files.rs'
        if not source.exists():
            self.skipTest('PRX source tree not available')
        layout = source.read_text().split('SPLIT_FILE_LAYOUT', 1)[1].split('];', 1)[0]
        self.assertIn(f'("{adapter.PROFILE_FRAGMENT}", ', layout,
                      'PRX skips config.d files outside SPLIT_FILE_LAYOUT, dropping the whole profile')


class DescendantCleanupTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform.startswith('linux'), 'requires Linux /proc and setsid')
    def test_deadline_cleanup_kills_separate_session_descendants(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            executable = root / 'prx-stand-in'
            shutil.copyfile(shutil.which('sh'), executable)
            executable.chmod(0o700)
            marker, ready = root / 'marker', root / 'ready'
            child = 'echo $$ > "$2"; while :; do echo x >> "$1"; sleep 0.1; done'
            parent = subprocess.Popen([str(executable), '-c',
                'setsid sh -c "$1" sh "$2" "$3" & wait', 'sh', child, str(marker), str(ready)])
            child_pid = None
            try:
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if ready.exists() and marker.exists():
                        child_pid = int(ready.read_text())
                        if marker.stat().st_size >= 4:
                            break
                    time.sleep(0.02)
                self.assertIsNotNone(child_pid, 'stand-in child did not start')
                self.assertGreaterEqual(marker.stat().st_size, 4, 'marker must grow before cleanup')
                # Model Harbor's host-side wait deadline without signaling PRX.
                with self.assertRaises(subprocess.TimeoutExpired):
                    parent.wait(timeout=0.2)
                self.assertIsNone(parent.poll(), 'PRX must remain alive at the exec deadline')
                subprocess.run(['sh', '-c', adapter.KILL_PRX],
                    env={**os.environ, 'PRX_EXE': str(executable)}, timeout=10, check=True)
                parent.wait(timeout=2)
                size = marker.stat().st_size
                # This is the specified one-second post-cleanup observation window.
                time.sleep(1)
                self.assertEqual(marker.stat().st_size, size, 'detached tool child survived cleanup')
                stat_path = Path(f'/proc/{child_pid}/stat')
                if stat_path.exists():
                    self.assertEqual(stat_path.read_text().rsplit(') ', 1)[1].split()[0], 'Z',
                                     'detached child must be dead (an unreaped zombie is allowed)')
            finally:
                if child_pid is not None:
                    try:
                        os.killpg(child_pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                parent.kill()
                parent.wait(timeout=2)
