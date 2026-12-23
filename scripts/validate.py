"""Validate all plugins in the winc-plugins repository."""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXPECTED_SCHEMA = "https://winc.si/schema/plugin.schema.json"
WINC_VAR_RE = re.compile(
    r"\$\{(?:file|folder|workspace|input|setting|selection|cursor|env|line|word)(?::[^}]+)?\}"
)

SHELLS = {"sh", "bash", "zsh", "powershell", "pwsh"}


def check_command(command: dict, errors: list[str], name: str) -> None:
    label = f"[{name}] command '{command.get('id')}'"
    # Winc strips WINC_ variables before starting a terminal.
    env = command.get("env", {})
    if isinstance(env, dict):
        maps = [env, *(v for v in env.values() if isinstance(v, dict))]
        reserved = sorted({key for group in maps for key in group if key.startswith("WINC_")})
        if reserved:
            errors.append(f"{label} sets reserved environment variables {reserved}")

    program = command.get("command")
    programs = program.values() if isinstance(program, dict) else [program]
    if not any(isinstance(p, str) and p in SHELLS for p in programs):
        return
    args = command.get("args")
    for values in args.values() if isinstance(args, dict) else [args]:
        if not isinstance(values, list):
            continue
        for i, script in enumerate(values):
            if (
                i > 0
                and values[i - 1] in ("-c", "-Command")
                and isinstance(script, str)
                and WINC_VAR_RE.search(script)
            ):
                errors.append(f"{label} interpolates Winc variables directly in shell script")


def main() -> int:
    errors: list[str] = []

    plugin_dirs = sorted(
        p for p in (ROOT / "plugins").iterdir() if p.is_dir() and not p.name.startswith(".")
    )

    if not plugin_dirs:
        errors.append("[plugins] no plugin directories found")

    seen_ids: dict[str, str] = {}
    for pdir in plugin_dirs:
        name = pdir.name
        manifest_path = pdir / "plugin.json"
        if not manifest_path.exists():
            errors.append(f"[{name}] missing plugin.json")
            continue

        raw_json = manifest_path.read_text(encoding="utf-8")
        try:
            manifest = json.loads(raw_json)
        except json.JSONDecodeError as exc:
            errors.append(f"[{name}] invalid JSON in plugin.json: {exc}")
            continue

        if not isinstance(manifest, dict):
            errors.append(f"[{name}] plugin.json must be an object")
            continue

        if manifest.get("$schema") != EXPECTED_SCHEMA:
            errors.append(
                f"[{name}] $schema must be '{EXPECTED_SCHEMA}' (got {manifest.get('$schema')!r})"
            )

        if manifest.get("manifestVersion") != 1 or type(manifest.get("manifestVersion")) is not int:
            errors.append(f"[{name}] manifestVersion must be 1")
        expected_type = "code" if "main" in manifest else "declarative"
        if manifest.get("type") != expected_type:
            errors.append(f"[{name}] type must be '{expected_type}'")
        if not isinstance(manifest.get("license"), str) or not manifest["license"].strip():
            errors.append(f"[{name}] missing license declaration")
        if not (pdir / "LICENSE").is_file():
            errors.append(f"[{name}] missing LICENSE file")

        pid = manifest.get("id")
        if not isinstance(pid, str) or not pid:
            errors.append(f"[{name}] missing or invalid id")
        else:
            if pid in seen_ids:
                errors.append(f"[{name}] duplicate plugin id '{pid}' (also in {seen_ids[pid]})")
            seen_ids[pid] = name

        version = manifest.get("version")
        if not isinstance(version, str) or not version:
            errors.append(f"[{name}] missing or invalid version")

        if not (pdir / "README.md").is_file():
            errors.append(f"[{name}] missing README.md")

        contributes = manifest.get("contributes", {})
        commands = contributes.get("commands", []) if isinstance(contributes, dict) else None
        if not isinstance(commands, list) or not all(isinstance(cmd, dict) for cmd in commands):
            errors.append(f"[{name}] contributes.commands must be an array of objects")
        else:
            for command in commands:
                check_command(command, errors, name)

        # Icons check
        icons_dir = pdir / "icons"
        sources = [raw_json, *(f.read_text(encoding="utf-8") for f in pdir.rglob("*.rs"))]
        referenced_icons = set(re.findall(r'"icons/([^"]+)"', "\n".join(sources)))
        for icon in sorted(referenced_icons):
            icon_path = icons_dir / icon
            if not icon_path.exists():
                errors.append(f"[{name}] missing referenced icon: icons/{icon}")

        locales_dir = pdir / "locales"
        if locales_dir.is_dir():
            for lf in sorted(locales_dir.glob("*.json")):
                try:
                    data = json.loads(lf.read_text(encoding="utf-8"))
                except json.JSONDecodeError as exc:
                    errors.append(f"[{name}] invalid JSON in locales/{lf.name}: {exc}")
                    continue
                if not isinstance(data, dict) or not all(isinstance(v, str) for v in data.values()):
                    errors.append(f"[{name}] locales/{lf.name} must map strings to strings")
                    continue

        # Snippets JSON check
        snippets_dir = pdir / "snippets"
        if snippets_dir.exists():
            for sf in sorted(snippets_dir.glob("*.json")):
                try:
                    json.loads(sf.read_text(encoding="utf-8"))
                except json.JSONDecodeError as exc:
                    errors.append(f"[{name}] invalid JSON in snippets/{sf.name}: {exc}")

    if errors:
        print(f"Validation failed with {len(errors)} error(s):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(f"OK: validated {len(plugin_dirs)} plugins.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
