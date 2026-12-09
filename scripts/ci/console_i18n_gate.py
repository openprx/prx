#!/usr/bin/env python3
"""Validate Web Console v2 15-locale i18n parity, logical CSS, and generated keys."""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

EXPECTED_LOCALES = (
    "en",
    "zh-CN",
    "zh-TW",
    "ja",
    "ko",
    "es",
    "fr",
    "de",
    "pt-BR",
    "ru",
    "ar",
    "hi",
    "id",
    "it",
    "tr",
)

PLACEHOLDER_RE = re.compile(r"\{(\w+)\}")
PHYSICAL_CSS_RE = re.compile(
    r"""(?:^|[\s"'`:])(?:-?(?:ml|mr|pl|pr)-[A-Za-z0-9_.\[\]/]+|text-(?:left|right))(?=$|[\s"'`;])"""
)


def repo_root() -> Path:
    return Path(
        subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
    )


def render_keys_ts(keys: list[str]) -> str:
    lines = [
        "// Generated from locales/console/en.json by scripts/gen-i18n-keys.mjs. Do not edit by hand.",
        "// biome-ignore format: generated compact key union",
        "export type MessageKey =",
    ]
    for index in range(0, len(keys), 4):
        chunk = [json.dumps(k) for k in keys[index : index + 4]]
        suffix = ";" if index + 4 >= len(keys) else ""
        lines.append(f"  | {' | '.join(chunk)}{suffix}")
    lines.append("")
    return "\n".join(lines)


def load_locale_json(path: Path) -> tuple[dict[str, object] | None, str | None]:
    if not path.is_file():
        return None, f"missing locale file: {path}"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return None, f"invalid JSON in {path}: {exc}"
    if not isinstance(data, dict):
        return None, f"expected JSON object in {path}"
    return data, None


def validate_locales(root: Path) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    locales_dir = root / "locales" / "console"
    en_path = locales_dir / "en.json"
    en_data, en_err = load_locale_json(en_path)
    if en_err or en_data is None:
        return [en_err or f"failed to load {en_path}"], []

    en_keys = set(en_data.keys())
    en_placeholders: dict[str, list[str]] = {}
    for key, value in en_data.items():
        if not isinstance(value, str) or not value.strip():
            errors.append(f"en.json: key {key!r} must be a non-empty string")
        else:
            en_placeholders[key] = sorted(PLACEHOLDER_RE.findall(value))

    for tag in EXPECTED_LOCALES:
        path = locales_dir / f"{tag}.json"
        data, err = load_locale_json(path)
        if err or data is None:
            errors.append(err or f"failed to load {path}")
            continue
        keys = set(data.keys())
        missing = sorted(en_keys - keys)
        extra = sorted(keys - en_keys)
        if missing:
            sample = ", ".join(missing[:5])
            errors.append(f"{tag}.json: missing {len(missing)} key(s) (e.g. {sample})")
        if extra:
            sample = ", ".join(extra[:5])
            errors.append(f"{tag}.json: extra {len(extra)} key(s) (e.g. {sample})")
        for key, value in data.items():
            if not isinstance(value, str) or not value.strip():
                errors.append(f"{tag}.json: key {key!r} must be a non-empty string")
                continue
            if key in en_placeholders:
                actual_ph = sorted(PLACEHOLDER_RE.findall(value))
                if actual_ph != en_placeholders[key]:
                    errors.append(
                        f"{tag}.json: placeholder mismatch for {key!r}: "
                        f"expected {en_placeholders[key]}, got {actual_ph}"
                    )

    return errors, sorted(en_data.keys())


def validate_keys_gen(root: Path, sorted_keys: list[str]) -> list[str]:
    if not sorted_keys:
        return []
    keys_path = root / "console" / "src" / "i18n" / "keys.gen.ts"
    if not keys_path.is_file():
        return ["console/src/i18n/keys.gen.ts is missing; run `bun run i18n:gen`"]
    expected = render_keys_ts(sorted_keys)
    actual = keys_path.read_text(encoding="utf-8")
    if actual != expected:
        return ["console/src/i18n/keys.gen.ts is out of date; run `bun run i18n:gen`"]
    return []


def validate_logical_css(root: Path) -> list[str]:
    errors: list[str] = []
    src_dir = root / "console" / "src"
    if not src_dir.is_dir():
        return [f"missing directory: {src_dir}"]
    for path in sorted(src_dir.rglob("*")):
        if not path.is_file() or path.suffix.lower() not in {".tsx", ".css"}:
            continue
        rel = path.relative_to(root).as_posix()
        for line_no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            match = PHYSICAL_CSS_RE.search(line)
            if match:
                token = match.group(0).strip()
                errors.append(
                    f"{rel}:{line_no}: forbidden physical directional CSS class {token!r}"
                )
    return errors


def main() -> int:
    root = repo_root()
    locale_errors, sorted_keys = validate_locales(root)
    key_errors = validate_keys_gen(root, sorted_keys)
    css_errors = validate_logical_css(root)
    all_errors = [*locale_errors, *key_errors, *css_errors]

    if all_errors:
        print("Console i18n gate FAILED:")
        for item in all_errors:
            print(f"  - {item}")
        return 1

    print(
        f"Console i18n gate OK: {len(EXPECTED_LOCALES)} locales, "
        f"{len(sorted_keys)} keys, keys.gen.ts fresh, 0 physical directional CSS hits."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
