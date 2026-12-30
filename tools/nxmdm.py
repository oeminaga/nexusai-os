#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write, check and sign a NexusAI device management profile (`nxmdm 2`).

    nxmdm.py new   --device ID|'*' --seq N [--days 30] [--startup APP|keep:APP|off]
                   [--lock on|off] [--require APP[=SHA256] ...]
                   [--bluetooth on|off|unmanaged] [--bluetooth-level high|standard|basic]
                   [--bluetooth-allow 'ADDRESS[ random]' ...]
                   [--command '<id> reboot|run-app APP' ...] --out FILE
    nxmdm.py check FILE
    nxmdm.py sign  FILE --key KEY.pem [--mldsa-key PQ.pem] [--allow-classical]
    nxmdm.py report FILE          # read a device report (nxmdm-report 2)
    nxmdm.py fleet  FLEET [--push PROFILE] [--csv OUT]   # every device's report, as a table

`check` mirrors the device parser (crates/nxmdm); the two are held together
by tests/fixtures/mdm/.  `sign` writes FILE.sig for the device path
/var/nxmdm/incoming/profile.conf with the profile's `seq` as the counter, and
FILE.upload with both in one text.  With a management service: paste
FILE.upload into the device's page; the device fetches it once a second person
has approved it.  Without one: deliver FILE and FILE.sig to that folder (for
example with `nxdev push`); the device applies the profile at its next idle
prompt and answers in /var/nxmdm/report.txt.

A profile runs out after --days (at most 365).  A profile with commands names
one device.  The signing key is the site's management key, baked into its
devices' images; it is not the config-signing key.  Keep it offline.
"""
from __future__ import annotations

import argparse
import base64
import datetime
import pathlib
import re
import struct
import subprocess
import sys

DEVICE_PATH = "/var/nxmdm/incoming/profile.conf"
REPORT_PATH = "/var/nxmdm/report.txt"
MAX_COMMANDS, MAX_REQUIRED, MAX_BYTES, NAME_MAX = 8, 16, 4096, 24
DEFAULT_DAYS, MAX_DAYS = 30, 365
MAX_SENSORS, LEVELS = 8, ("high", "standard", "basic")
TIME_FORM = "%Y-%m-%dT%H:%MZ"
SPACE = " \t\n\x0c\r"
DIGEST = re.compile(r"[0-9a-f]{64}\Z")
TIME = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}Z\Z")
NAME = re.compile(r"[a-z0-9_-]{1,%d}\Z" % NAME_MAX)
ADDRESS = re.compile(r"[0-9a-f]{2}(:[0-9a-f]{2}){5}\Z")
NUMBER = re.compile(r"[0-9]{1,19}\Z")


class Refusal(Exception):
    """A stable code and what it means."""

    TEXT = {
        "MD01": "first line is not `nxmdm 2`",
        "MD02": "no `end` line, or text after it",
        "MD03": "a line this version does not know",
        "MD04": "a value is not a valid name, number, digest or time",
        "MD05": "a required line is missing, repeated or out of order",
        "MD06": "too many commands or required apps, or the file is too large",
        "MD12": "a profile for every device (`*`) may not carry commands, a lock line or a bluetooth line",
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


def _sensor(words: list[str]) -> str:
    """`ADDRESS` or `ADDRESS random`; a random address that changes cannot be listed."""
    random = words[1:] == ["random"]
    if not ADDRESS.match(words[0]) or (random and int(words[0][:2], 16) < 0xC0):
        raise Refusal("MD04")
    return " ".join(words)


def _time(text: str) -> datetime.datetime:
    """`YYYY-MM-DDTHH:MMZ`, UTC, from 1970 on; the one spelling the device reads."""
    if not TIME.match(text) or text < "1970":
        raise Refusal("MD04")
    try:
        return datetime.datetime.strptime(text, TIME_FORM).replace(tzinfo=datetime.timezone.utc)
    except ValueError:
        raise Refusal("MD04") from None


def read_profile(path: str) -> dict:
    """The file's own bytes: no newline is changed before the device sees it."""
    try:
        return parse(pathlib.Path(path).read_bytes().decode())
    except UnicodeDecodeError:
        raise Refusal("MD01") from None


def parse(text: str) -> dict:
    """The device's parse, line for line."""
    if len(text.encode()) > MAX_BYTES:
        raise Refusal("MD06")
    lines = [line.split("#", 1)[0].strip(SPACE) for line in text.split("\n")]
    if not lines or lines[0] != "nxmdm 2":
        raise Refusal("MD01")
    device = seq = expires = startup = lock = None
    radio = level = None
    unmanaged = False
    sensors: list[str] = []
    required: dict[str, str | None] = {}
    commands: list[tuple[int, str, str | None]] = []
    ended_at = None
    for index, line in enumerate(lines[1:], start=1):
        if not line:
            continue
        if line == "end":
            ended_at = index
            break
        words = re.split(f"[{SPACE}]+", line)
        key, rest = words[0], words[1:]
        if key == "device" and len(rest) == 1:
            value = rest[0] if rest[0] == "*" else _name(rest[0])
            if device is not None:
                raise Refusal("MD05")
            device = value
        elif key == "seq" and len(rest) == 1:
            value = _number(rest[0], 2**64 - 1)
            if value == 0:  # the state of a device that has applied nothing
                raise Refusal("MD04")
            if seq is not None:
                raise Refusal("MD05")
            seq = value
        elif key == "expires" and len(rest) == 1:
            when = _time(rest[0])
            if expires is not None:
                raise Refusal("MD05")
            expires = when
        elif key == "startup" and (rest == ["off"] or (len(rest) == 2 and rest[0] in ("app", "keep"))):
            value = "off" if rest == ["off"] else ("keep:" if rest[0] == "keep" else "") + _name(rest[1])
            if startup is not None:
                raise Refusal("MD05")
            startup = value
        elif key == "lock" and rest in (["on"], ["off"]):
            if lock is not None:
                raise Refusal("MD05")
            lock = rest[0]
        elif key == "bluetooth" and rest in (["on"], ["off"]):
            if radio is not None:
                raise Refusal("MD05")
            radio = rest == ["on"]
        elif key == "bluetooth" and rest == ["unmanaged"]:
            if unmanaged:
                raise Refusal("MD05")
            unmanaged = True
        elif key == "bluetooth" and len(rest) == 2 and rest[0] == "level" and rest[1] in LEVELS:
            if level is not None:
                raise Refusal("MD05")
            level = rest[1]
        elif key == "bluetooth" and rest[:1] == ["allow"] and (
                len(rest) == 2 or (len(rest) == 3 and rest[2] == "random")):
            sensor = _sensor(rest[1:])
            if sensor in sensors:
                raise Refusal("MD05")
            if len(sensors) >= MAX_SENSORS:
                raise Refusal("MD06")
            sensors.append(sensor)
        elif key == "require" and rest[:1] == ["app"] and (
                len(rest) == 2 or (len(rest) == 4 and rest[2] == "sha256")):
            app = _name(rest[1])
            digest = rest[3] if len(rest) == 4 else None
            if digest is not None and not DIGEST.match(digest):
                raise Refusal("MD04")
            if app in required:
                raise Refusal("MD05")
            if len(required) >= MAX_REQUIRED:
                raise Refusal("MD06")
            required[app] = digest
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
    if device is None or seq is None or expires is None:
        raise Refusal("MD05")
    bluetooth: dict | str | None = None
    if unmanaged:
        if radio is not None or level or sensors:
            raise Refusal("MD05")
        bluetooth = "unmanaged"
    elif radio is not None:
        bluetooth = {"on": radio, "level": level or "standard", "sensors": sensors}
    elif level or sensors:
        raise Refusal("MD05")
    if device == "*" and (commands or lock or bluetooth):
        raise Refusal("MD12")
    return {"device": device, "seq": seq, "expires": expires, "startup": startup, "lock": lock,
            "bluetooth": bluetooth, "required": required, "commands": commands}


def render(device: str, seq: int, startup: str | None, required: list[str],
           commands: list[str] | None = None, *, days: int = DEFAULT_DAYS,
           lock: str | None = None, bluetooth: dict | str | None = None) -> str:
    """`required` entries are `APP` or `APP=SHA256`; `bluetooth` is what `parse` returns."""
    if not 1 <= days <= MAX_DAYS:
        raise ValueError(f"--days must be 1 to {MAX_DAYS}")
    end = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=days)
    lines = ["nxmdm 2", f"device {device}", f"seq {seq}", f"expires {end.strftime(TIME_FORM)}"]
    if startup:
        keep = startup.startswith("keep:")
        lines.append("startup off" if startup == "off" else
                     f"startup {'keep' if keep else 'app'} {startup.removeprefix('keep:')}")
    if lock:
        lines.append(f"lock {lock}")
    if bluetooth == "unmanaged":
        lines.append("bluetooth unmanaged")
    elif bluetooth:
        lines += [f"bluetooth {'on' if bluetooth['on'] else 'off'}",
                  f"bluetooth level {bluetooth.get('level') or 'standard'}"]
        lines += [f"bluetooth allow {sensor}" for sensor in bluetooth.get("sensors") or []]
    for need in required:
        app, _, digest = need.partition("=")
        lines.append(f"require app {app}" + (f" sha256 {digest}" if "=" in need else ""))
    lines += [f"command {command}" for command in commands or []]
    lines += ["end", ""]
    return "\n".join(lines)


def parse_report(text: str) -> dict:
    lines = text.splitlines()
    if not lines or lines[0] != "nxmdm-report 2" or lines[-1] != "end":
        raise ValueError("not a complete nxmdm-report 2")
    out: dict = {"apps": {}, "missing": [], "different": [], "commands": []}
    for line in lines[1:-1]:
        key, _, value = line.partition(" ")
        if key == "app":
            name, kind, digest = value.split(" ")
            out["apps"][name] = (kind, digest)
        elif key in ("missing", "different"):
            out[key].append(value)
        elif key == "command":
            ident, status, action = value.split(" ", 2)
            out["commands"].append((int(ident), status, action))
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


def upload_text(profile: bytes, signature: bytes) -> str:
    """Both files as one text for the service's upload field: the body the
    device later gets (`pack` in crates/nxmdm/src/sync.rs) in base64."""
    packed = b"NXMP0001" + struct.pack("<II", len(profile), len(signature)) + profile + signature
    return ("-----BEGIN NXMDM PROFILE-----\n" + base64.encodebytes(packed).decode()
            + "-----END NXMDM PROFILE-----\n")


def fleet_row(device: dict, report: dict | None, error: str = "") -> list[str]:
    """One line of the fleet table.  A report that names another device is
    an error, never that device's row."""
    if report is not None and report.get("device") != device["device"]:
        error, report = f"report is from {report.get('device')}", None
    if report is None:
        return [device["device"], device["host"], "-", "-", "-", "-", error or "no report"]
    notes = [f"{key} {name}" for key in ("missing", "different") for name in report[key]]
    notes += [f"command {ident} {status}" for ident, status, _ in report["commands"] if status != "done"]
    if report.get("lock", "off") != "off":
        notes.append("locked" if report["lock"] == "on" else "unlocked at the device")
    if report.get("bluetooth") == "damaged":
        notes.append("bluetooth damaged")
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
    target = read_profile(args.push)["device"] if args.push else None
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
    new.add_argument("--startup", metavar="APP|keep:APP|off",
                     help="keep:APP starts the app again whenever it ends")
    new.add_argument("--days", type=int, default=DEFAULT_DAYS, help=f"runs out after this many days (1 to {MAX_DAYS})")
    new.add_argument("--lock", choices=("on", "off"), help="close or open the device's own console")
    new.add_argument("--bluetooth", choices=("on", "off", "unmanaged"),
                     help="switch the radio and set a policy; unmanaged ends the policy")
    new.add_argument("--bluetooth-level", choices=LEVELS, help="standard when left out")
    new.add_argument("--bluetooth-allow", action="append", default=[], metavar="'ADDRESS[ random]'",
                     help=f"a sensor staff may pair without an Admin (up to {MAX_SENSORS})")
    new.add_argument("--require", action="append", default=[], metavar="APP[=SHA256]",
                     help="SHA256: `py_app.py digest` of a Python app, of the file for a Wasm app")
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
            bluetooth = args.bluetooth
            if bluetooth in ("on", "off"):
                bluetooth = {"on": bluetooth == "on", "level": args.bluetooth_level, "sensors": args.bluetooth_allow}
            elif args.bluetooth_level or args.bluetooth_allow:
                raise ValueError("--bluetooth-level and --bluetooth-allow need --bluetooth on or off")
            text = render(args.device, args.seq, args.startup, args.require, args.command, days=args.days,
                          lock=args.lock, bluetooth=bluetooth)
            parse(text)
            pathlib.Path(args.out).write_text(text)
            print(f"nxmdm: wrote {args.out}")
        elif args.cmd == "check":
            doc = read_profile(args.file)
            radio = doc["bluetooth"] or "unchanged"
            if isinstance(radio, dict):
                radio = (f"{'on' if radio['on'] else 'off'}, level {radio['level']}, "
                         f"{len(radio['sensors'])} sensor(s)")
            print(f"nxmdm: ok - device {doc['device']} seq {doc['seq']} "
                  f"expires {doc['expires'].strftime(TIME_FORM)} "
                  f"startup {doc['startup'] or 'unchanged'} lock {doc['lock'] or 'unchanged'} "
                  f"bluetooth {radio} "
                  f"{len(doc['required'])} required app(s) {len(doc['commands'])} command(s)")
        elif args.cmd == "sign":
            doc = read_profile(args.file)
            left = doc["expires"] - datetime.datetime.now(datetime.timezone.utc)
            if not datetime.timedelta(0) < left <= datetime.timedelta(days=MAX_DAYS, minutes=1):
                raise ValueError(f"expires must be in the future and at most {MAX_DAYS} days away")
            cmd = [sys.executable, str(pathlib.Path(__file__).with_name("sign_config.py")), "sign",
                   "--key", args.key, "--file", args.file, "--device-path", DEVICE_PATH,
                   "--role", "management", "--counter", str(doc["seq"])]
            if args.mldsa_key:
                cmd += ["--mldsa-key", args.mldsa_key]
            if args.allow_classical:
                cmd.append("--allow-classical")
            subprocess.run(cmd, check=True)
            body, signature = (pathlib.Path(args.file + end).read_bytes() for end in ("", ".sig"))
            pathlib.Path(args.file + ".upload").write_text(upload_text(body, signature))
            print(f"nxmdm: signed for {DEVICE_PATH}: upload the text in {args.file}.upload to the service, "
                  f"or push {args.file} as profile.conf and its .sig")
        elif args.cmd == "fleet":
            return fleet(args)
        else:
            doc = parse_report(pathlib.Path(args.file).read_text())
            print(f"device {doc.get('device')}  os {doc.get('os')}  profile-seq {doc.get('profile-seq')}  "
                  f"lock {doc.get('lock')}  compliant {doc.get('compliant')}")
            if "bluetooth" in doc:
                print(f"  bluetooth {doc['bluetooth']}")
            for key in ("missing", "different"):
                for name in doc[key]:
                    print(f"  {key} app {name}")
            for ident, status, action in doc["commands"]:
                print(f"  command {ident} {action}: {status}")
            if "profile-refused" in doc:
                print(f"  last profile refused: {doc['profile-refused']}")
    except (Refusal, ValueError) as err:
        print(f"nxmdm: refused - {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
