#!/usr/bin/env python3
"""Validate all YAML, TOML, JSON, and JSONC files under system_files/, config/, and .github/."""

from __future__ import annotations

import json
import sys
import tomllib
from pathlib import Path

try:
    import yaml
except ImportError as exc:
    raise SystemExit(
        "error: PyYAML is required (install with `pip install pyyaml` or `dnf install python3-pyyaml`)"
    ) from exc


SCAN_DIRS = ("system_files", "config", ".github")
EXTENSIONS = {".yml", ".yaml", ".toml", ".json", ".jsonc"}


def strip_jsonc_comments(text: str) -> str:
    """Strip // line comments and /* ... */ block comments outside quoted strings."""
    out: list[str] = []
    i = 0
    n = len(text)
    in_string = False
    escaped = False

    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""

        if in_string:
            out.append(ch)
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_string = False
            i += 1
            continue

        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
        elif ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                if text[i] == "\n":
                    out.append("\n")
                i += 1
            i += 2
        else:
            out.append(ch)
            i += 1

    return "".join(out)


def validate_file(path: Path) -> None:
    suffix = path.suffix.lower()
    content = path.read_text(encoding="utf-8")

    if suffix in {".yml", ".yaml"}:
        list(yaml.safe_load_all(content))
    elif suffix == ".toml":
        tomllib.loads(content)
    elif suffix == ".json":
        json.loads(content)
    elif suffix == ".jsonc":
        json.loads(strip_jsonc_comments(content))


def main() -> int:
    root = Path.cwd()
    files: list[Path] = []

    for rel_dir in SCAN_DIRS:
        base = root / rel_dir
        if not base.exists():
            continue
        for path in sorted(base.rglob("*")):
            if path.is_file() and path.suffix.lower() in EXTENSIONS:
                files.append(path)

    errors: list[tuple[Path, Exception]] = []
    for path in files:
        try:
            validate_file(path)
            print(f"OK   {path.relative_to(root)}")
        except Exception as exc:  # noqa: BLE001
            errors.append((path, exc))
            print(f"FAIL {path.relative_to(root)}: {exc}", file=sys.stderr)

    print(f"\nValidated {len(files)} config file(s); {len(errors)} failure(s).")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
