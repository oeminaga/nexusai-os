#!/usr/bin/env python3
"""`app.profile`: how the OS treats a vendor's app (2026-12-25).

  tools/app_profile.py check <app folder>     name the first mistake

Host mirror of src/kernel/app_profile.rs; tests/fixtures/app_profile/ holds the
two together.  Guide: docs/development/app-profile.md.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

FILE = "app.profile"
MAX_BYTES = 2048
NAME = re.compile(r"[a-z0-9_-]{1,24}")
VERSION = re.compile(r"[A-Za-z0-9._-]{1,24}")
MODULE = re.compile(r"[a-z_][a-z0-9_]{0,23}")
MAX_MAINS = 8


class Bad(Exception):
    def __init__(self, line: int, why: str):
        super().__init__(f"line {line}: {why}")


def _number(text: str, low: int, high: int):
    return int(text) if re.fullmatch(r"[0-9]{1,9}", text) and low <= int(text) <= high else None


def _main_entry(value: str) -> tuple[str, str]:
    words = value.split()
    if not words or not MODULE.fullmatch(words[0]) or words[0] in ("main", "app"):
        raise ValueError("main: a module name of a-z 0-9 _, not `main` or `app`")
    rule = words[1] if len(words) > 1 else "app"
    if rule == "core" or (rule in ("restart", "stop") and words[2:3] == ["core"]):
        raise ValueError("main: no core can be chosen, Python runs on one core")
    if len(words) > 2 or (len(words) == 2 and rule not in ("restart", "stop")):
        raise ValueError("main: <module>, then nothing, restart or stop")
    return words[0], rule


def parse(data: bytes, folder: str) -> dict:
    """The settings of the app in folder `folder`; raises Bad."""
    if len(data) > MAX_BYTES:
        raise Bad(1, "larger than 2048 bytes")
    got: dict = {}
    head = ended = False
    last = 0
    for i, raw in enumerate(data.split(b"\n"), 1):
        if not all(0x20 <= b <= 0x7E or b in b"\t\r" for b in raw):
            raise Bad(i, "only plain ASCII text")
        line = raw.decode("ascii").split("#", 1)[0].strip(" \t\r")
        if not line:
            continue
        last = i
        if ended:
            raise Bad(i, "text after `end`")
        parts = re.split(r"[ \t]", line, maxsplit=1)
        key, value = parts[0], parts[1].strip(" \t\r") if len(parts) > 1 else ""
        if not head:
            if (key, value) != ("nxapp", "1"):
                raise Bad(i, "the first line must be `nxapp 1`")
            head = True
            continue
        if key == "end" and not value:
            ended = True
            continue
        if key == "name":
            if not NAME.fullmatch(value):
                raise Bad(i, "not an app name")
            if value != folder:
                raise Bad(i, "not the name of the app's folder")
            new = value
        elif key == "version":
            if not VERSION.fullmatch(value):
                raise Bad(i, "version: 1 to 24 of a-z A-Z 0-9 . - _")
            new = value
        elif key in ("on-exit", "on-crash"):
            if value not in ("restart", "stop"):
                raise Bad(i, f"{key}: restart or stop")
            new = value
        elif key == "on-hang":
            new = _number(value, 5, 3600)
            if new is None:
                raise Bad(i, "on-hang: 5 to 3600 seconds")
        elif key == "state":
            words = re.split(r"[ \t]", value, maxsplit=1)
            if value == "none":
                new = ("none", 0)
            elif len(words) == 2 and words[0] in ("memory", "disk"):
                kib = _number(words[1].strip(" \t\r"), 1, 256)
                if kib is None:
                    raise Bad(i, "state: 1 to 256 KiB")
                new = (words[0], kib)
            else:
                raise Bad(i, "state: none, memory <KiB> or disk <KiB>")
        elif key == "screensaver":
            if value not in ("on", "off"):
                raise Bad(i, "screensaver: on or off")
            new = value
        elif key == "main":
            try:
                entry = _main_entry(value)
            except ValueError as e:
                raise Bad(i, str(e)) from None
            mains = got.setdefault("main", [])
            if entry[0] in (m for m, _ in mains):
                raise Bad(i, "main: this module is named twice")
            if len(mains) == MAX_MAINS:
                raise Bad(i, "main: at most 8 lines")
            mains.append(entry)
            continue
        else:
            raise Bad(i, "unknown line")
        if key in got:
            raise Bad(i, "setting given twice")
        got[key] = new
    if not ended:
        raise Bad(max(last, 1), "no `end` line")
    for key in ("name", "version"):
        if key not in got:
            raise Bad(last, f"no `{key}` line")
    return {"on-exit": "stop", "on-crash": "stop", "on-hang": None, "state": ("none", 0),
            "screensaver": "on", "main": [], **got}


def describe(p: dict) -> str:
    """One line per profile, the form of tests/fixtures/app_profile/expected.txt."""
    return (f"{p['name']} {p['version']} exit={p['on-exit']} crash={p['on-crash']}"
            f" hang={p['on-hang'] or 0} state={p['state'][0]}/{p['state'][1]}"
            f" screensaver={p['screensaver']}"
            + (" main=" + ",".join(f"{m}/{rule}" for m, rule in p["main"]) if p["main"] else ""))


def check_folder(folder: Path) -> str | None:
    """The settings in words, None without a profile; raises Bad."""
    file = folder / FILE
    if not file.is_file():
        return None
    data = file.read_bytes()
    profile = parse(data, folder.name)
    for module, _ in profile["main"]:
        if not (folder / f"{module}.py").is_file():
            line = next(i for i, raw in enumerate(data.decode().split("\n"), 1)
                        if raw.split("#", 1)[0].split()[:2] == ["main", module])
            raise Bad(line, f"main: there is no {module}.py in the app's folder")
    return describe(profile)


def code_files(folder: Path) -> list[str]:
    """The files an image takes along beside main.py when the profile has `main`
    lines: every .py file of the folder itself, as build.rs does it."""
    file = folder / FILE
    if not file.is_file() or not parse(file.read_bytes(), folder.name)["main"]:
        return []
    return sorted(f.name for f in folder.iterdir() if f.suffix == ".py" and f.name != "main.py" and f.is_file())


def main(argv: list[str]) -> int:
    if len(argv) != 2 or argv[0] != "check":
        print(__doc__, file=sys.stderr)
        return 2
    folder = Path(argv[1]).resolve()
    try:
        found = check_folder(folder)
    except (Bad, OSError) as e:
        print(f"app_profile: {folder.name}/{FILE}: {e}", file=sys.stderr)
        return 1
    print(f"app_profile: {found}" if found else f"app_profile: {folder.name} has no {FILE}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
