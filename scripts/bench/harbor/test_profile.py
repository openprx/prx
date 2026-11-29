import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from profile import PRICES, check, identity, load_profile, render


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / 'bench.toml'
        self.prices = dict.fromkeys(PRICES, 1.0)
        self.profile = {'provider': 'prx', 'model': 'prx-fixture', 'context_window': 64000,
                        'prices': self.prices, 'proxy': 'none', 'native_tools': True}
        self.render()

    def render(self):
        return render(self.path, self.profile, self.prices, 'custom:http://127.0.0.1:12345/v1')

    def test_required_profile_values(self):
        c = check(self.path)
        self.assertEqual(c['reliability'], {'fallback_providers': [], 'model_fallbacks': {},
                                         'api_keys': []})
        self.assertEqual(c['agent']['compaction'],
                         {'mode': 'switch', 'memory_flush': False, 'max_context_tokens': 64000})
        self.assertEqual(c['memory'], {'backend': 'sqlite', 'auto_save': False, 'embedding_provider': 'none'})
        self.assertFalse(c['auth']['codex_auth_json_auto_import'])
        self.assertEqual(c['autonomy'], {'level': 'full', 'workspace_only': False,
            'forbidden_paths': [], 'acknowledge_unrestricted_profile': True, 'max_cost_per_day_cents': 100000})
        self.assertEqual(c['cost']['daily_limit_usd'], 1000)
        self.assertEqual(c['cost']['monthly_limit_usd'], 10000)
        self.assertEqual(c['tool_tiering']['always_exclude'], ['delegate', 'sessions_spawn'])
        self.assertNotIn('api_key', c)
        self.assertNotIn('providers', c)
        self.assertNotIn('router', c)
        self.assertFalse(c['decision_engine']['enabled'])
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)

    def test_all_substitution_surfaces_rejected(self):
        base = self.path.read_text()
        changes = [
            base.replace('fallback_providers = []', 'fallback_providers = ["other"]'),
            base.replace('model_fallbacks = {}', 'model_fallbacks = {"prx-fixture" = ["prx-other-fixture"]}'),
            base.replace('api_keys = []', 'api_keys = ["other-key"]'),
        ]
        changes += [base + f'\n[{table}]\n{key} = [{{ model = "other" }}]\n'
                    for table, key in [('router', 'models'), ('query_classification', 'rules'), ('task_routing', 'rules')]]
        changes += [f'{key} = [{{ model = "other" }}]\n' + base for key in ('model_routes', 'embedding_routes')]
        for changed in changes:
            with self.subTest(profile=changes.index(changed)):
                self.path.write_text(changed)
                with self.assertRaises(ValueError):
                    check(self.path)

    def test_static_fallback_check_cli(self):
        self.path.write_text(self.path.read_text().replace('model_fallbacks = {}',
                            'model_fallbacks = {"prx-fixture" = ["prx-other-fixture"]}'))
        with tempfile.TemporaryFile() as output:
            result = subprocess.run([sys.executable, str(Path(__file__).with_name('profile.py')),
                                     'check', str(self.path)], stdout=output, stderr=output, timeout=30)
            self.assertNotEqual(result.returncode, 0, 'injected fallback must fail static validation')

    def test_removed_enabled_keys_refused_even_false(self):
        base = self.path.read_text()
        for table in ('router', 'query_classification', 'task_routing'):
            for value in ('true', 'false'):
                with self.subTest(table=table, value=value):
                    self.path.write_text(base + f'\n[{table}]\nenabled = {value}\n')
                    with self.assertRaises(ValueError):
                        check(self.path)

    def test_missing_and_invalid_price_refused(self):
        for prices in ({}, {**self.prices, 'input': float('nan')}, {**self.prices, 'output': -1}):
            with self.subTest(prices=prices), self.assertRaises(ValueError):
                render(self.path, self.profile, prices)

    def test_model_split_and_provider_override(self):
        self.assertEqual(identity('prx/namespace/model'), ('prx', 'namespace/model'))
        with self.assertRaises(ValueError):
            identity('custom:http://localhost/model')
        with self.assertRaises(ValueError):
            identity('prx/model', 'openai')

    def test_compaction_must_stay_on_with_explicit_window_and_default_retries(self):
        base = self.path.read_text()
        for changed in (base.replace('mode = "switch"', 'mode = "off"'),
                        base.replace('max_context_tokens = 64000\n', ''),
                        base.replace('[memory]', 'provider_retries_marker = 1\n[memory]').replace(
                            'api_keys = []', 'api_keys = []\nprovider_retries = 1'),
                        base + 'api_key = "x"\n'):
            with self.subTest(changed=changed[:40]):
                self.path.write_text(changed)
                with self.assertRaises(ValueError):
                    check(self.path)

    def test_shipped_profiles_load_and_render(self):
        for name in ('mock', 'kimi', 'openai-codex'):
            with self.subTest(name=name):
                profile = load_profile(name)
                render(self.path, profile)
                self.assertNotIn('temperature', self.path.read_text())
        self.assertEqual(load_profile('kimi')['provider'], 'kimi-code')
        self.assertEqual(load_profile('mock')['proxy'], 'none')

    def test_profile_validation(self):
        path = Path(self.temp.name) / 'p.toml'
        base = 'provider = "a"\nmodel = "b"\ncontext_window = 10\n[prices]\n' + ''.join(f'{k} = 0\n' for k in PRICES)
        path.write_text(base)
        self.assertEqual(load_profile(path)['proxy'], 'key')
        for bad in (base + 'surprise = 1\n', base.replace('context_window = 10', 'context_window = 0'),
                    base.replace('model = "b"\n', ''), 'proxy = "x"\n' + base):
            path.write_text(bad)
            with self.subTest(bad=bad[:30]), self.assertRaises(ValueError):
                load_profile(path)
