#!/usr/bin/env python3
"""Write `main.binaries` into the plugin manifests of native plugins.

Usage: python3 -I scripts/binaries.py <tag>

A native plugin is a folder in plugins/ with both Cargo.toml and plugin.json. The
release <tag> of DEEIX-AI/winc-plugins must hold <folder>-<os>-<arch>.zip for
every target of every native plugin. Nothing is written unless all are present.
"""

import hashlib
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = "DEEIX-AI/winc-plugins"
TARGETS = [
    "macos-arm64",
    "macos-x64",
    "linux-arm64",
    "linux-x64",
    "windows-arm64",
    "windows-x64",
]
ROOT = Path(__file__).resolve().parent.parent
TAG = re.compile(r"native-v[0-9A-Za-z._-]+")
DIGEST = re.compile(r"sha256:([0-9a-f]{64})")


def fail(message):
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def gh(*args):
    try:
        return subprocess.run(
            ["gh", *args], check=True, capture_output=True, text=True
        ).stdout
    except FileNotFoundError:
        fail("the gh command is not installed")
    except subprocess.CalledProcessError as e:
        fail(f"gh {' '.join(args)} failed: {e.stderr.strip()}")


def native_plugins():
    return sorted(
        p.name
        for p in (ROOT / "plugins").iterdir()
        if (p / "Cargo.toml").is_file() and (p / "plugin.json").is_file()
    )


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def describe(tag, asset, scratch):
    """Return the manifest entry of one release asset."""
    name = asset["name"]
    size = asset["size"]
    match = DIGEST.fullmatch(asset.get("digest") or "")
    if match:
        sha256 = match.group(1)
    else:
        print(f"downloading {name} to hash it")
        gh("release", "download", tag, "--repo", REPO, "--pattern", name, "--dir", scratch)
        path = Path(scratch) / name
        sha256 = sha256_of(path)
        if path.stat().st_size != size:
            fail(f"{name} downloaded with a size other than {size}")
    url = f"https://github.com/{REPO}/releases/download/{tag}/{name}"
    return {"url": url, "sha256": sha256, "size": size}


def skip_space(text, i):
    while text[i] in " \t\r\n":
        i += 1
    return i


def skip_string(text, i):
    i += 1
    while text[i] != '"':
        i += 2 if text[i] == "\\" else 1
    return i + 1


def skip_value(text, i):
    if text[i] == '"':
        return skip_string(text, i)
    if text[i] in "{[":
        depth = 0
        while True:
            c = text[i]
            if c == '"':
                i = skip_string(text, i)
                continue
            if c in "{[":
                depth += 1
            elif c in "}]":
                depth -= 1
            i += 1
            if depth == 0:
                return i
    while text[i] not in ",}] \t\r\n":
        i += 1
    return i


def members(text, start):
    """List (key, key_start, value_start, value_end) of the object opening at start."""
    found = []
    i = start + 1
    while True:
        i = skip_space(text, i)
        if text[i] == "}":
            return found
        key_start = i
        i = skip_string(text, i)
        key = json.loads(text[key_start:i])
        i = skip_space(text, i)
        i = skip_space(text, i + 1)
        end = skip_value(text, i)
        found.append((key, key_start, i, end))
        i = skip_space(text, end)
        if text[i] == ",":
            i += 1


def render(entries, indent):
    lines = ["{"]
    for n, target in enumerate(TARGETS):
        entry = entries[target]
        comma = "," if n < len(TARGETS) - 1 else ""
        lines += [
            f'{indent}  "{target}": {{',
            f'{indent}    "url": {json.dumps(entry["url"])},',
            f'{indent}    "sha256": {json.dumps(entry["sha256"])},',
            f'{indent}    "size": {entry["size"]}',
            f"{indent}  }}{comma}",
        ]
    lines.append(f"{indent}}}")
    return "\n".join(lines)


def rewrite(text, entries):
    """Return the manifest text with main.binaries set, touching nothing else."""
    root = skip_space(text, 0)
    main = next((m for m in members(text, root) if m[0] == "main"), None)
    if main is None or text[main[2]] != "{":
        fail("plugin.json has no main object")
    inner = members(text, main[2])
    last = inner[-1]
    line = text.rfind("\n", 0, last[1]) + 1
    indent = text[line : last[1]]
    if indent.strip():
        indent = "    "
    block = render(entries, indent)
    existing = next((m for m in inner if m[0] == "binaries"), None)
    if existing:
        return text[: existing[2]] + block + text[existing[3] :]
    return text[: last[3]] + f',\n{indent}"binaries": {block}' + text[last[3] :]


def main():
    if len(sys.argv) != 2 or not TAG.fullmatch(sys.argv[1]):
        fail("usage: python3 -I scripts/binaries.py native-v<version>")
    tag = sys.argv[1]
    assets = {
        a["name"]: a
        for a in json.loads(
            gh("release", "view", tag, "--repo", REPO, "--json", "assets")
        )["assets"]
    }
    plugins = native_plugins()
    if not plugins:
        fail("no native plugin found")
    missing = [
        f"{plugin}-{target}.zip"
        for plugin in plugins
        for target in TARGETS
        if f"{plugin}-{target}.zip" not in assets
    ]
    if missing:
        fail(f"release {tag} lacks: {', '.join(missing)}")

    updates = []
    with tempfile.TemporaryDirectory() as scratch:
        for plugin in plugins:
            path = ROOT / "plugins" / plugin / "plugin.json"
            text = path.read_text(encoding="utf-8")
            old = json.loads(text).get("main", {}).get("binaries", {})
            entries = {
                target: describe(tag, assets[f"{plugin}-{target}.zip"], scratch)
                for target in TARGETS
            }
            updated = rewrite(text, entries)
            if json.loads(updated)["main"]["binaries"] != entries:
                fail(f"plugins/{plugin}/plugin.json would not hold the new entries")
            updates.append((plugin, path, text, updated, old, entries))

    for plugin, path, text, updated, old, entries in updates:
        if updated == text:
            print(f"{plugin}: unchanged")
            continue
        path.write_text(updated, encoding="utf-8")
        print(f"{plugin}: wrote {path.relative_to(ROOT)}")
        for target in TARGETS:
            state = "unchanged" if old.get(target) == entries[target] else (
                "updated" if target in old else "added"
            )
            print(f"  {target}: {state}, {entries[target]['size']} bytes")


if __name__ == "__main__":
    main()
