#!/usr/bin/env python3
"""Validate YAML, TOML, JSON/JSONC, INI, Mako, Sway, COSMIC RON, and SVG assets."""

from __future__ import annotations

import configparser
import json
import re
import sys
import tomllib
import xml.etree.ElementTree as ET
from pathlib import Path

try:
    import yaml
except ImportError as exc:
    raise SystemExit(
        "error: PyYAML is required (install with `pip install pyyaml` or `dnf install python3-pyyaml`)"
    ) from exc


SCAN_DIRS = ("system_files", "config", ".github")
EXTENSIONS = {".yml", ".yaml", ".toml", ".json", ".jsonc", ".ini", ".svg"}

SWAY_ALLOWED_DIRECTIVES = {
    "set",
    "font",
    "output",
    "gaps",
    "default_border",
    "default_floating_border",
    "client.focused",
    "client.focused_inactive",
    "client.unfocused",
    "client.urgent",
    "client.placeholder",
    "client.background",
    "exec",
    "exec_always",
    "input",
    "bindsym",
    "bindcode",
    "floating_modifier",
    "for_window",
    "assign",
    "bar",
    "include",
    "workspace",
}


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


def validate_ini(content: str) -> None:
    parser = configparser.ConfigParser(interpolation=None)
    parser.read_string(content)


def validate_mako_config(content: str) -> None:
    for lineno, raw in enumerate(content.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            if len(line) < 3:
                raise ValueError(f"line {lineno}: empty section header")
            continue
        if "=" not in line:
            raise ValueError(f"line {lineno}: expected key=value, got {line!r}")


def validate_sway_config(content: str) -> None:
    brace_depth = 0
    continued = False
    for lineno, raw in enumerate(content.splitlines(), 1):
        line = raw.strip()
        if continued:
            continued = line.endswith("\\")
            continue
        if not line or line.startswith("#"):
            continue
        brace_depth += line.count("{") - line.count("}")
        if brace_depth < 0:
            raise ValueError(f"line {lineno}: unmatched '}}'")
        if brace_depth == 0:
            if line in {"}"}:
                continue
            directive = line.split()[0]
            if directive not in SWAY_ALLOWED_DIRECTIVES:
                raise ValueError(f"line {lineno}: unexpected Sway directive {directive!r}")
            if directive == "set":
                parts = line.split(None, 2)
                if len(parts) < 3 or not parts[1].startswith("$"):
                    raise ValueError(f"line {lineno}: malformed `set` directive")
        continued = line.endswith("\\")
    if brace_depth != 0:
        raise ValueError(f"unbalanced braces in Sway config (depth={brace_depth})")


def validate_ron_balance(content: str) -> None:
    """Lightweight bracket/quote balance check for RON files (full parse runs in cargo test)."""
    stack: list[str] = []
    pairs = {")": "(", "]": "[", "}": "{"}
    in_str = False
    escaped = False
    for ch in content:
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch in "([{":
            stack.append(ch)
        elif ch in ")]}":
            if not stack or stack.pop() != pairs[ch]:
                raise ValueError(f"unbalanced delimiter {ch!r}")
    if in_str:
        raise ValueError("unterminated string literal in RON file")
    if stack:
        raise ValueError(f"unclosed delimiters in RON file: {stack!r}")
    if not re.search(r"\S", content):
        raise ValueError("empty RON file")


def validate_file(path: Path) -> None:
    rel = path.as_posix()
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
    elif suffix == ".ini":
        validate_ini(content)
    elif suffix == ".svg":
        ET.fromstring(content)
    elif rel.endswith("skel/.config/mako/config"):
        validate_mako_config(content)
    elif rel.endswith("skel/.config/sway/config"):
        validate_sway_config(content)
    elif "/skel/.config/cosmic/" in rel:
        validate_ron_balance(content)


def main() -> int:
    root = Path.cwd()
    files: list[Path] = []

    for rel_dir in SCAN_DIRS:
        base = root / rel_dir
        if not base.exists():
            continue
        for path in sorted(base.rglob("*")):
            if not path.is_file():
                continue
            rel = path.as_posix()
            if (
                path.suffix.lower() in EXTENSIONS
                or rel.endswith("skel/.config/mako/config")
                or rel.endswith("skel/.config/sway/config")
                or "/skel/.config/cosmic/" in rel
            ):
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
