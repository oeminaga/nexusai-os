#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write, check and sign a NexusAI device management profile (`nxmdm 1`).

    nxmdm.py new   --device ID|'*' --seq N [--startup APP|off] [--require APP ...]
                   [--command '<id> reboot|run-app APP' ...] --out FILE
    nxmdm.py check FILE
    nxmdm.py sign  FILE --key KEY.pem [--mldsa-key PQ.pem] [--allow-classical]
    nxmdm.py report FILE          # read a device report (nxmdm-report 1)
    nxmdm.py fleet  FLEET [--push PROFILE] [--csv OUT]   # every device's report, as a table

`check` mirrors the device parser (src/kernel/mdm_doc.rs); the two are held
together by tests/fixtures/mdm/.  `sign` writes FILE.sig for the device path
/var/nxmdm/incoming/profile.conf with the profile's `seq` as the counter.
Deliver both files to that folder (for example with `nxdev push`); the
device applies the profile at its next idle prompt and answers in
/var/nxmdm/report.txt.

The signing key is the device's config-signing key.  Keep it offline.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys

DEVICE_PATH = "/var/nxmdm/incoming/profile.conf"
REPORT_PATH = "/var/nxmdm/report.txt"
MAX_COMMANDS, MAX_REQUIRED, MAX_BYTES, NAME_MAX = 8, 16, 4096, 24
NAME = re.compile(r"[a-z0-9_-]{1,%d}\Z" % NAME_MAX)
NUMBER = re.compile(r"[0-9]{1,19}\Z")


class Refusal(Exception):
    """A stable code (MD01..MD08) and what it means."""

    TEXT = {
        "MD01": "first line is not `nxmdm 1`",
        "MD02": "no `end` line, or text after it",
        "MD03": "a line this version does not know",
        "MD04": "a value is not a valid name or number",
        "MD05": "a required line is missing, repeated or out of order",
        "MD06": "too many commands or required apps, or the file is too large",
    }

    def __init__(self, code: str) -> None:
        super().__init__(f"{code}: {self.TEXT[code]}")
        self.code = code


def _number(text: str, limit: int) -> int:
    if not NUMBER.match(text) or int(text) > limit:
        raise Refusal("MD04")
    return int(text)


def _name(text: str) -> str:
    if not NAME.match(text):
        raise Refusal("MD04")
    return text


def parse(text: str) -> dict:
    """The device's parse, line for line."""
    if len(text.encode()) > MAX_BYTES:
        raise Refusal("MD06")
    lines = [line.split("#", 1)[0].strip() for line in text.splitlines()]
    if not lines or lines[0] != "nxmdm 1":
        raise Refusal("MD01")
    device = seq = startup = None
    required: list[str] = []
    commands: list[tuple[int, str, str | None]] = []
    ended_at = None
    for index, line in enumerate(lines[1:], start=1):
        if not line:
            continue
        if line == "end":
            ended_at = index
            break
        words = line.split()
        key, rest = words[0], words[1:]
        if key == "device" and len(rest) == 1:
            if device is not None:
                raise Refusal("MD05")
            device = rest[0] if rest[0] == "*" else _name(rest[0])
        elif key == "seq" and len(rest) == 1:
            if seq is not None:
                raise Refusal("MD05")
            seq = _number(rest[0], 2**64 - 1)
            if seq == 0:  # the state of a device that has applied nothing
                raise Refusal("MD04")
        elif key == "startup" and (rest == ["off"] or (len(rest) == 2 and rest[0] == "app")):
            if startup is not None:
                raise Refusal("MD05")
            startup = "off" if rest == ["off"] else _name(rest[1])
        elif key == "require" and len(rest) == 2 and rest[0] == "app":
            app = _name(rest[1])
            if len(required) >= MAX_REQUIRED:
                raise Refusal("MD06")
            if app in required:
                raise Refusal("MD05")
            required.append(app)
        elif key == "command" and rest:
            ident = _number(rest[0], 2**32 - 1)
            verb = rest[1:]
            if verb == ["reboot"]:
                action = ("reboot", None)
            elif len(verb) == 2 and verb[0] == "run-app":
                action = ("run-app", _name(verb[1]))
            else:
                raise Refusal("MD03")
            if ident == 0 or (commands and commands[-1][0] >= ident):
                raise Refusal("MD05")
            if len(commands) >= MAX_COMMANDS:
                raise Refusal("MD06")
            commands.append((ident, *action))
        else:
            raise Refusal("MD03")
    if ended_at is None or any(lines[ended_at + 1:]):
        raise Refusal("MD02")
    if device is None or seq is None:
        raise Refusal("MD05")
    return {"device": device, "seq": seq, "startup": startup, "required": required,
            "commands": commands}


def render(device: str, seq: int, startup: str | None, required: list[str],
           commands: list[str] | None = None) -> str:
    lines = ["nxmdm 1", f"device {device}", f"seq {seq}"]
    if startup:
        lines.append("startup off" if startup == "off" else f"startup app {startup}")
    lines += [f"require app {app}" for app in required]
    lines += [f"command {command}" for command in commands or []]
    lines += ["end", ""]
    return "\n".join(lines)


def parse_report(text: str) -> dict:
    lines = text.splitlines()
    if not lines or lines[0] != "nxmdm-report 1" or lines[-1] != "end":
        raise ValueError("not a complete nxmdm-report 1")
    out: dict = {"apps": {}, "missing": []}
    for line in lines[1:-1]:
        key, _, value = line.partition(" ")
        if key == "app":
            name, _, kind = value.partition(" ")
            out["apps"][name] = kind
        elif key == "missing":
            out["missing"].append(value)
        else:
            out[key] = value
    return out


def parse_fleet(text: str) -> list[dict]:
    """A fleet file: one device per line, `<device-id> <host> [port]`;
    `#` starts a comment.  The id is the one baked into that device's image."""
    out = []
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].split()
        if not line:
            continue
        if len(line) not in (2, 3) or not NAME.match(line[0]):
            raise ValueError(f"fleet line {number}: want `<device-id> <host> [port]`")
        port = int(line[2]) if len(line) == 3 else 22
        if not 0 < port < 65536:
            raise ValueError(f"fleet line {number}: port")
        out.append({"device": line[0], "host": line[1], "port": port})
    if len({d["device"] for d in out}) != len(out):
        raise ValueError("fleet: a device id is listed twice")
    return out


def fleet_row(device: dict, report: dict | None, error: str = "") -> list[str]:
    """One line of the fleet table.  A report that names another device is
    an error, never that device's row."""
    if report is not None and report.get("device") != device["device"]:
        error, report = f"report is from {report.get('device')}", None
    if report is None:
        return [device["device"], device["host"], "-", "-", "-", "-", error or "no report"]
    notes = [f"missing {name}" for name in report["missing"]]
    if "profile-refused" in report:
        notes.append(f"refused {report['profile-refused']}")
    return [device["device"], device["host"], report.get("os", "-"), report.get("profile-seq", "-"),
            report.get("startup", "-"), report.get("compliant", "-"), ", ".join(notes)]


def _nxdev(device: dict, ssh: list[str], *command: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(pathlib.Path(__file__).with_name("nxdev.py")), "--host", device["host"],
         "--port", str(device["port"]), *ssh, *command], capture_output=True, text=True)


def deliver(device: dict, ssh: list[str], profile: str) -> str:
    """Upload a signed profile.  The body goes first: the device looks only
    when the signature file is there."""
    for local, remote in ((profile, DEVICE_PATH), (profile + ".sig", DEVICE_PATH + ".sig")):
        done = _nxdev(device, ssh, "push", local, remote)
        if done.returncode != 0:
            lines = (done.stderr or done.stdout).strip().splitlines()
            return lines[-1] if lines else "push failed"
    return ""


def fetch_report(device: dict, ssh: list[str], folder: pathlib.Path) -> tuple[dict | None, str]:
    local = folder / f"{device['device']}.report.txt"
    done = _nxdev(device, ssh, "pull", REPORT_PATH, str(local))
    if done.returncode != 0 or not local.exists():
        return None, "unreachable or no report"
    try:
        return parse_report(local.read_text()), ""
    except ValueError as err:
        return None, str(err)


def fleet(args) -> int:
    devices = parse_fleet(pathlib.Path(args.fleet_file).read_text())
    ssh = [part for flag in ("user", "identity", "known_hosts") if getattr(args, flag)
           for part in ("--" + flag.replace("_", "-"), getattr(args, flag))]
    target = parse(pathlib.Path(args.push).read_text())["device"] if args.push else None
    folder = pathlib.Path(args.out)
    folder.mkdir(parents=True, exist_ok=True)
    rows = []
    for device in devices:
        error = ""
        if target in ("*", device["device"]):
            error = deliver(device, ssh, args.push)
        report, why = fetch_report(device, ssh, folder)
        rows.append(fleet_row(device, report, error or why))
    head = ["device", "host", "os", "profile-seq", "startup", "compliant", "notes"]
    widths = [max(len(row[i]) for row in [head] + rows) for i in range(len(head))]
    for row in [head] + rows:
        print("  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip())
    if args.csv:
        import csv
        with open(args.csv, "w", newline="") as handle:
            # A leading quote keeps a spreadsheet from reading a cell as a formula.
            csv.writer(handle).writerows(
                [head] + [[("'" + c) if c[:1] in "=+-@" and c != "-" else c for c in row] for row in rows])
    return 0 if all(row[5] == "yes" for row in rows) else 2


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    new = sub.add_parser("new")
    new.add_argument("--device", required=True)
    new.add_argument("--seq", type=int, required=True)
    new.add_argument("--startup")
    new.add_argument("--require", action="append", default=[])
    new.add_argument("--command", action="append", default=[],
                     help="'<id> reboot' or '<id> run-app <name>'; ids rise, each runs once")
    new.add_argument("--out", required=True)
    chk = sub.add_parser("check")
    chk.add_argument("file")
    sig = sub.add_parser("sign")
    sig.add_argument("file")
    sig.add_argument("--key", required=True)
    sig.add_argument("--mldsa-key")
    sig.add_argument("--allow-classical", action="store_true")
    rep = sub.add_parser("report")
    rep.add_argument("file")
    flt = sub.add_parser("fleet")
    flt.add_argument("fleet_file")
    flt.add_argument("--push", metavar="PROFILE",
                     help="deliver this signed profile (and PROFILE.sig) to each device it names first")
    flt.add_argument("--out", default="nxmdm-reports", help="folder for the pulled reports")
    flt.add_argument("--csv", help="also write the table as CSV")
    for flag in ("--user", "--identity", "--known-hosts"):
        flt.add_argument(flag)
    args = ap.parse_args(argv)

    try:
        if args.cmd == "new":
            text = render(args.device, args.seq, args.startup, args.require, args.command)
            parse(text)
            pathlib.Path(args.out).write_text(text)
            print(f"nxmdm: wrote {args.out}")
        elif args.cmd == "check":
            doc = parse(pathlib.Path(args.file).read_text())
            print(f"nxmdm: ok - device {doc['device']} seq {doc['seq']} "
                  f"startup {doc['startup'] or 'unchanged'} "
                  f"{len(doc['required'])} required app(s) {len(doc['commands'])} command(s)")
        elif args.cmd == "sign":
            doc = parse(pathlib.Path(args.file).read_text())
            cmd = [sys.executable, str(pathlib.Path(__file__).with_name("sign_config.py")), "sign",
                   "--key", args.key, "--file", args.file, "--device-path", DEVICE_PATH,
                   "--role", "config", "--counter", str(doc["seq"])]
            if args.mldsa_key:
                cmd += ["--mldsa-key", args.mldsa_key]
            if args.allow_classical:
                cmd.append("--allow-classical")
            subprocess.run(cmd, check=True)
            print(f"nxmdm: signed for {DEVICE_PATH} (push {args.file} as profile.conf and its .sig)")
        elif args.cmd == "fleet":
            return fleet(args)
        else:
            doc = parse_report(pathlib.Path(args.file).read_text())
            print(f"device {doc.get('device')}  os {doc.get('os')}  profile-seq {doc.get('profile-seq')}  "
                  f"compliant {doc.get('compliant')}")
            for name in doc["missing"]:
                print(f"  missing app {name}")
            if "profile-refused" in doc:
                print(f"  last profile refused: {doc['profile-refused']}")
    except Refusal as err:
        print(f"nxmdm: refused - {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
