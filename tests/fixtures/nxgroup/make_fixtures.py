#!/usr/bin/env python3
"""Regenerate the redundancy-group fixtures: `python3 make_fixtures.py`.

Each `<name>.json` is a declaration; `<name>.nxgr` is what the tool packs
from it and `<name>.report.txt` what it reports.  `bad_GRnn_*` must be
refused with that code by BOTH the tool and the kernel parser (the Rust
test reads the code from the file name).  GR01-GR03 are byte damage to a
good file and have no JSON.
"""
import copy
import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "tools"))
import nxgroup  # noqa: E402


def member(i, domain=None, second=None):
    m = {"id": i, "kind": "board", "domain": domain or f"board-{chr(96 + i)}",
         "address": f"10.0.0.{10 + i}", "cert_sha256": f"{i * 17:02x}" * 32}
    if second:
        m["address2"] = second
    return m


def base(group, ids, **kw):
    doc = {"format": "nxgroup/1", "group": group, "members": [member(i) for i in ids], "witness": "none",
           "outputs": {"service_address": "10.0.0.10", "listeners": ["fhir", "dicom"], "display": True},
           "peer_hw": {"storage": "separate"},
           "timing": dict(nxgroup.DEFAULT_TIMING)}
    doc.update(kw)
    return doc


three = base("ward-3", [1, 2, 3], required_tolerance=["member-crash", "board-fault"])
dual_arb = base("theatre-2", [1, 2], witness="vendor-arbiter", required_tolerance=["member-crash", "board-fault"])
dual_arb["members"] = [member(1, second="192.168.77.1"), member(2, second="192.168.77.2")]
dual_arb["peer_hw"] = {"fence": {"bus": 3, "pin": 12, "active": "low"},
                       "select": {"bus": 3, "pin": 14, "active": "high"}, "storage": "separate"}
dual_none = base("cart-7", [1, 2])
same = base("bench-1", [1, 2, 3])
for m in same["members"]:
    m["domain"] = "board-a"
wit = base("ward-4", [1, 2, 3], witness="member:3")

OK = {"ok_three_boards": three, "ok_dual_arbiter": dual_arb, "ok_dual_none": dual_none,
      "ok_same_domain": same, "ok_witness_member": wit}


def bad(src, **change):
    d = copy.deepcopy(src)
    for k, v in change.items():
        d[k] = v
    return d


dup = bad(three)
dup["members"][2]["id"] = 1
slice_ = bad(three)
slice_["members"][1]["kind"] = "slice"
shared = bad(dual_none, peer_hw={"storage": "shared"})
lease = bad(three, timing={"heartbeat_ms": 100, "lease_ms": 2000, "elect_min_ms": 1500, "elect_max_ms": 3000})
BAD = {"bad_GR04_one_member": bad(three, members=[member(1)]),
       "bad_GR05_duplicate": dup,
       "bad_GR07_safety_mcu": bad(dual_none, witness="safety-mcu"),
       "bad_GR07_witness_unknown": bad(three, witness="member:9"),
       "bad_GR08_shared_no_fence": shared,
       "bad_GR09_lease": lease,
       "bad_GR10_slice": slice_,
       "bad_GR11_required": bad(same, required_tolerance=["board-fault"]),
       "bad_GR11_manual_only": bad(dual_none, required_tolerance=["member-crash"])}

for old in list(HERE.glob("*.json")) + list(HERE.glob("*.nxgr")) + list(HERE.glob("*.report.txt")):
    old.unlink()
for name, doc in OK.items():
    nxgroup.check(doc)
    (HERE / f"{name}.json").write_text(json.dumps(doc, indent=2) + "\n")
    (HERE / f"{name}.nxgr").write_bytes(nxgroup.pack(doc))
    (HERE / f"{name}.report.txt").write_text(nxgroup.report(doc))
for name, doc in BAD.items():
    (HERE / f"{name}.json").write_text(json.dumps(doc, indent=2) + "\n")
    if "GR11" not in name:  # the kernel never sees required_tolerance
        (HERE / f"{name}.nxgr").write_bytes(nxgroup.pack(doc))
good = nxgroup.pack(three)
(HERE / "bad_GR01_magic.nxgr").write_bytes(b"NXGR0002" + good[8:])
(HERE / "bad_GR02_version.nxgr").write_bytes(good[:8] + b"\x02" + good[9:])
(HERE / "bad_GR03_truncated.nxgr").write_bytes(good[:-1])
print(f"{len(OK)} ok, {len(BAD) + 3} bad fixtures written")
