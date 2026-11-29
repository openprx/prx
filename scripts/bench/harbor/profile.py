"""Render and validate the exact uploaded fixed-model benchmark profile."""
import argparse
import json
import math
import os
from pathlib import Path
import sys
import tomllib

MAX_CONFIG = 1024 * 1024
PRICES = ("input", "output", "cache_read", "cache_write")


def read_bounded(path, limit=MAX_CONFIG):
    with Path(path).open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"file exceeds {limit} bytes: {Path(path).name}")
    return data


def identity(model_name, provider_override=None):
    provider, sep, model = model_name.partition("/")
    if not sep or not provider or not model:
        raise ValueError("model must be provider/model")
    if provider.startswith("custom:"):
        raise ValueError("custom providers require an explicit provider adapter argument")
    if provider_override is not None:
        if not provider_override.startswith(("custom:http://", "custom:https://")):
            raise ValueError("provider override is only for custom HTTP smoke endpoints")
        provider = provider_override
    return provider, model


def check(path):
    """Validate a rendered fragment: fixed model, no substitution surface, required profile values."""
    config = tomllib.loads(read_bounded(path).decode())
    for table in ("router", "query_classification", "task_routing"):
        if "enabled" in config.get(table, {}):
            raise ValueError(f"removed gate: {table}.enabled")
    for table, key in (("reliability", "fallback_providers"),
                       ("reliability", "model_fallbacks"), ("reliability", "api_keys"),
                       ("query_classification", "rules"), ("task_routing", "rules"),
                       ("router", "models")):
        if config.get(table, {}).get(key):
            raise ValueError(f"fixed-model violation: {table}.{key}")
    for key in ("model_routes", "embedding_routes"):
        if config.get(key):
            raise ValueError(f"fixed-model violation: {key}")
    if config.get("api_key"):
        raise ValueError("a rendered fragment must not carry a credential")
    expected = tomllib.loads(read_bounded(Path(__file__).with_name("prx_bench_profile.toml")).decode())
    def verify(actual, required, prefix=""):
        for key, value in required.items():
            found = actual.get(key)
            if isinstance(value, dict):
                if not isinstance(found, dict):
                    raise ValueError(f"missing profile table: {prefix}{key}")
                verify(found, value, f"{prefix}{key}.")
            elif found != value:
                raise ValueError(f"incorrect profile value: {prefix}{key}")
    verify(config, expected)
    provider, model = config.get("default_provider"), config.get("default_model")
    if not provider or not model:
        raise ValueError("missing provider or model")
    # Context compaction is what the benchmark measures: it stays on with an explicit window.
    compaction = config.get("agent", {}).get("compaction", {})
    if compaction.get("mode") == "off" or not isinstance(compaction.get("max_context_tokens"), int):
        raise ValueError("compaction must be enabled with an explicit max_context_tokens")
    if "provider_retries" in config.get("reliability", {}):
        raise ValueError("provider retries must stay at PRX defaults")
    prices = config["cost"].get("prices", {}).get(f"{provider}/{model}", {})
    if set(prices) != set(PRICES) or any(
            isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v) or v < 0
            for v in prices.values()):
        raise ValueError("all four finite nonnegative prices are required")
    return config


PROFILE_KEYS = {"provider", "model", "native_tools", "context_window", "proxy", "temperature",
                "model_settings", "prices", "auth_source_dir", "auth_files"}


def load_profile(name_or_path):
    """Read a bench profile: a bare name under profiles/, or a path to a TOML file."""
    path = Path(name_or_path)
    if not path.suffix:
        path = Path(__file__).with_name("profiles") / (str(name_or_path) + ".toml")
    data = tomllib.loads(read_bounded(path).decode())
    unknown = set(data) - PROFILE_KEYS
    if unknown:
        raise ValueError(f"unknown profile keys: {sorted(unknown)}")
    for key in ("provider", "model", "context_window", "prices"):
        if key not in data:
            raise ValueError(f"profile is missing {key}")
    if set(data["prices"]) != set(PRICES):
        raise ValueError("profile prices need exactly " + ", ".join(PRICES))
    if data.get("proxy", "key") not in ("key", "none"):
        raise ValueError("profile proxy must be 'key' or 'none'")
    if not isinstance(data["context_window"], int) or data["context_window"] <= 0:
        raise ValueError("context_window must be a positive integer")
    temperature = data.get("temperature")
    if temperature is not None and (isinstance(temperature, bool) or not isinstance(temperature, (int, float))
                                    or not math.isfinite(temperature)):
        raise ValueError("temperature must be a finite number when set")
    data.setdefault("proxy", "key")
    data.setdefault("native_tools", False)
    data["name"] = path.stem
    return data


def render(out, profile, prices=None, provider_override=None, api_url=None):
    """Write the credential-free config.d fragment for one trial and return its text."""
    provider = provider_override or profile["provider"]
    model = profile["model"]
    prices = profile["prices"] if prices is None else prices
    if set(prices) != set(PRICES):
        raise ValueError("all four prices are required")
    q = json.dumps
    text = f"default_provider = {q(provider)}\ndefault_model = {q(model)}\n"
    if api_url is not None:
        # Endpoint override for a built-in provider; its name and catalog entry stay.
        text += f"api_url = {q(api_url)}\n"
    text += read_bounded(Path(__file__).with_name("prx_bench_profile.toml")).decode()
    # `[agent.compaction]` stays open in the base file so the window is appended to it.
    text = text.replace("[agent.compaction]\n", f"[agent.compaction]\nmax_context_tokens = {int(profile['context_window'])}\n", 1)
    text += f"\n[cost.prices.{q(provider + '/' + model)}]\n"
    text += "".join(f"{key} = {float(prices[key])}\n" for key in PRICES)
    settings = profile.get("model_settings")
    if settings:
        text += f"\n[model_settings.{q(provider + '/' + model)}]\n"
        text += f"context_window = {int(profile['context_window'])}\n"
        text += "".join(f"{key} = {q(value)}\n" for key, value in settings.items())
    out = Path(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as stream:
        stream.write(text)
    os.chmod(out, 0o600)
    check(out)
    return text


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    validator = sub.add_parser("check")
    validator.add_argument("path")
    renderer = sub.add_parser("render")
    renderer.add_argument("--out", required=True)
    renderer.add_argument("--profile", required=True)
    args = parser.parse_args()
    try:
        if args.command == "check":
            check(args.path)
        else:
            render(args.out, load_profile(args.profile))
    except (ValueError, OSError, tomllib.TOMLDecodeError):
        # Parser diagnostics may include config source.
        print("invalid benchmark profile", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
