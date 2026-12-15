#!/usr/bin/env python3
"""Redundancy group declarations (`nxgroup/1`).

    nxgroup.py check  <redundancy.json>           validate, exit 1 with a GRnn code
    nxgroup.py report <redundancy.json>           what this layout tolerates
    nxgroup.py pack   <redundancy.json> -o <out.nxgr>

Mirror of `crates/nxgroup/src/decl.rs` (same layout, same refusal codes);
the two are held together by `tests/fixtures/nxgroup/`.  GR11 and GR12 exist
only here: they concern `required_tolerance`, which the kernel never sees.

The report is reasoning about the declared layout, not a measurement, and
never a safety claim: identical software fails together on a repeatable
bug whatever the layout.
"""
import argparse
import ipaddress
import json
import struct
import sys

MAGIC = b"NXGR0001"
MAX_MEMBERS = 7
LISTENERS = {"fhir": 1, "mllp": 2, "dicom": 4, "ieee11073": 8}
LINES = ["fence", "alive", "select", "power_ok"]
CLASSES = ["member-crash", "board-fault", "software-bug"]
DEFAULT_TIMING = {"heartbeat_ms": 100, "lease_ms": 1000, "elect_min_ms": 1500, "elect_max_ms": 3000}


class Refused(Exception):
    def __init__(self, code, text):
        super().__init__(f"{code}: {text}")
        self.code = code


def _witness(doc):
    w = doc.get("witness", "none")
    if w == "none":
        return 0, 0
    if w == "vendor-arbiter":
        return 1, 0
    if w == "safety-mcu":
        return 3, 0
    if isinstance(w, str) and w.startswith("member:") and w[7:].isdigit():
        return 2, int(w[7:])
    return 255, 0


def _timing(doc):
    t = dict(DEFAULT_TIMING)
    t.update(doc.get("timing", {}))
    return t


def validate(doc):
    """Raise Refused with the first code the kernel parser would give."""
    if doc.get("format") != "nxgroup/1":
        raise Refused("GR02", "format must be \"nxgroup/1\"")
    members = doc.get("members", [])
    if not 2 <= len(members) <= MAX_MEMBERS:
        raise Refused("GR04", f"{len(members)} members; a group has 2 to {MAX_MEMBERS}")
    ids = [m.get("id") for m in members]
    if any(not isinstance(i, int) or not 1 <= i <= 255 for i in ids) or len(set(ids)) != len(ids):
        raise Refused("GR05", "member ids must be distinct numbers from 1 to 255")
    for m in members:
        if m.get("kind", "board") != "board":
            raise Refused("GR10", f"member {m['id']}: kind \"{m.get('kind')}\" is not supported yet (boards only)")
    kind, wid = _witness(doc)
    if kind == 3:
        raise Refused("GR07", "the safety MCU as witness is reserved and not built")
    if kind == 255 or (kind == 2 and wid not in ids):
        raise Refused("GR07", f"witness {doc.get('witness')!r} is not none, vendor-arbiter or member:<id of a member>")
    t = _timing(doc)
    if not (t["heartbeat_ms"] > 0 and t["heartbeat_ms"] * 3 <= t["lease_ms"] < t["elect_min_ms"] <= t["elect_max_ms"]):
        raise Refused("GR09", "timing needs 3 x heartbeat <= lease < elect_min <= elect_max")
    hw = doc.get("peer_hw", {})
    storage = hw.get("storage", "separate")
    if storage not in ("separate", "shared") or (storage == "shared" and "fence" not in hw):
        raise Refused("GR08", "shared storage needs a fence line")
    for name in LINES:
        line = hw.get(name)
        if line is not None and not (isinstance(line, dict)
                                     and isinstance(line.get("bus"), int) and 0 <= line["bus"] <= 4
                                     and isinstance(line.get("pin"), int) and 0 <= line["pin"] <= 31):
            raise Refused("GR12", f"peer_hw {name}: bus is a GPIO bank 0..4 and pin 0..31")
    for c in doc.get("required_tolerance", []):
        if c not in CLASSES:
            raise Refused("GR12", f"unknown tolerance class {c!r}; known: {', '.join(CLASSES)}")


def pack(doc):
    """The NXGR0001 bytes.  No semantic check: `validate` first."""
    members = doc.get("members", [])
    kind, wid = _witness(doc)
    t = _timing(doc)
    out_ = doc.get("outputs", {})
    hw = doc.get("peer_hw", {})
    listeners = 0
    for name in out_.get("listeners", []):
        listeners |= LISTENERS[name]
    b = bytearray(MAGIC)
    b += struct.pack("<BBBB", 1, len(members), kind, wid)
    b += struct.pack("<IIII", t["heartbeat_ms"], t["lease_ms"], t["elect_min_ms"], t["elect_max_ms"])
    b += ipaddress.IPv4Address(out_.get("service_address", "0.0.0.0")).packed
    b += struct.pack("<BBBB", listeners, int(bool(out_.get("display", False))),
                     {"separate": 0, "shared": 1}.get(hw.get("storage", "separate"), 2), 0)
    for name in LINES + [None]:
        line = hw.get(name) if name else None
        if line:
            b += struct.pack("<BBBB", 1, line["bus"], line["pin"], int(line.get("active", "high") == "high"))
        else:
            b += bytes(4)
    name = doc.get("group", "").encode("ascii")
    if len(name) > 16:
        raise Refused("GR12", "group name is longer than 16 characters")
    b += name.ljust(16, b"\0")
    assert len(b) == 72
    domains = []
    for m in members:
        d = m.get("domain", f"member-{m.get('id')}")
        if d not in domains:
            domains.append(d)
        fp = bytes.fromhex(m.get("cert_sha256", "00" * 32))
        if len(fp) != 32:
            raise Refused("GR12", f"member {m.get('id')}: cert_sha256 must be 64 hex digits")
        second = m.get("address2")
        b += struct.pack("<BBBB", m.get("id", 0) & 0xFF, {"board": 0}.get(m.get("kind", "board"), 1), domains.index(d), 0)
        b += ipaddress.IPv4Address(m.get("address", "0.0.0.0")).packed
        b += ipaddress.IPv4Address(second).packed if second else bytes(4)
        b += fp + bytes(4)
    return bytes(b)


def tolerance(doc):
    """{class: (survived, text)} for a validated document."""
    members = doc["members"]
    kind, wid = _witness(doc)
    n = len(members)
    auto = not (kind == 0 and n == 2)
    voters = n + (1 if kind == 1 else 0)
    need = voters // 2 + 1
    res = {}
    if auto:
        res["member-crash"] = (True, "survived (automatic takeover)")
    else:
        res["member-crash"] = (False, "manual takeover only (two members, no witness)")
    domains = {}
    for m in members:
        domains.setdefault(m.get("domain", f"member-{m['id']}"), []).append(m["id"])
    worst = None
    for d, ids in domains.items():
        left = voters - len(ids)
        can_lead = any(m["id"] not in ids and not (kind == 2 and m["id"] == wid) for m in members)
        if left < need or not can_lead:
            worst = (d, len(ids))
            break
    if worst:
        res["board-fault"] = (False, f"NOT survived (losing '{worst[0]}' removes {worst[1]} of {voters} voters)")
    elif not auto:
        res["board-fault"] = (False, "NOT survived automatically (manual takeover only)")
    else:
        res["board-fault"] = (True, "survived")
    res["software-bug"] = (False, "NOT survived (identical software on every member)")
    return res, len(domains)


def report(doc):
    res, ndom = tolerance(doc)
    w = doc.get("witness", "none")
    lines = [f"group {doc.get('group', '')}: {len(doc['members'])} members, {ndom} failure domain{'s' if ndom != 1 else ''}, witness {w}",
             f"  member hang or crash: {res['member-crash'][1]}",
             f"  board, card or power fault: {res['board-fault'][1]}",
             f"  repeatable software bug: {res['software-bug'][1]}"]
    if w == "vendor-arbiter":
        lines.append("  note: this assumes the arbiter shares no board and no supply with either member")
    return "\n".join(lines) + "\n"


def check(doc):
    validate(doc)
    res, _ = tolerance(doc)
    for c in doc.get("required_tolerance", []):
        if not res[c][0]:
            raise Refused("GR11", f"required_tolerance names '{c}', but this layout gives: {res[c][1]}")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("check", "report", "pack"):
        p = sub.add_parser(name)
        p.add_argument("file")
        if name == "pack":
            p.add_argument("-o", "--output", required=True)
    a = ap.parse_args(argv)
    try:
        with open(a.file, encoding="utf-8") as f:
            doc = json.load(f)
        check(doc)
        if a.cmd == "pack":
            with open(a.output, "wb") as f:
                f.write(pack(doc))
        if a.cmd in ("check", "report"):
            sys.stdout.write(report(doc))
    except Refused as e:
        print(f"nxgroup: {e}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError) as e:
        print(f"nxgroup: {a.file}: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
