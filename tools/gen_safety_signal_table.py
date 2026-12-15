#!/usr/bin/env python3
"""Generate the safety-link signal table from the medical catalog.

The medical catalog (`.agents/nexusai/medical/signals.json` + `units.json`) is
the single source of truth for signals, units and alarm limits (spec
docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md
section 5.7).  The safety MCU cannot parse JSON at run time, so this tool
compiles the release signals into `crates/nxsafe-link/src/generated.rs`, which
both the MCU firmware and the NexusAI kernel build from.  `CATALOG_DIGEST` in
that file is exchanged at the link handshake; a host and an MCU built from
different catalogs raise a technical alarm.

Which signals, and their wire index (= position in the list), come from
`crates/nxsafe-link/safety_signals.json`.  The table is APPEND-ONLY: a signal
index, a group's part index, a quantity index and a unit alternative's index
all travel on the wire and sit in the MCU's stored settings, so reordering or
removing any of them is refused.  The one way to renumber on purpose is to
raise `table_version` in the list file, which is wire-visible
(`TABLE_VERSION`, and the catalog digest changes with it).

The rule is checked three times: when regenerating (against the file on
disk), at commit time and in CI (`--check --against <git ref>`, against the
table committed there).  The second check is what catches a hand edit or a
deleted output file.

The list lives in the crate, not under `.agents/nexusai/`: a new file there
changes the agentic seed and stales the baked KV seed.

Hard bounds: a limit may carry `"hard": {"lo_min", "lo_max", "hi_min",
"hi_max", "can_disable"}`.  Without it the limit is NOT adjustable (bounds
equal the default, cannot be disabled).  This tool never invents a clinical
value; the catalog's signer adds them.

  gen_safety_signal_table.py                        regenerate
  gen_safety_signal_table.py --check                exit 1 if the committed file is stale
  gen_safety_signal_table.py --check --against REF  ...and refuse a renumbering since REF

Traceability: IEC 62304 5.3.5 (segregation), 8.1.2 (configuration items);
ISO 14971 (alarm limits as risk controls).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import subprocess
import sys
from decimal import ROUND_HALF_UP, Decimal

REPO = pathlib.Path(__file__).resolve().parents[1]
MAX_NUMERIC_VALUES = 16  # one NUMERICS message carries them all (msg::MAX_NUMERICS)
KINDS = {"numeric": "Numeric", "wave": "Wave", "group": "Group"}
PRIOS = {"low": "Low", "med": "Medium", "high": "High"}
DEFAULT_STALE_MS = 3000  # medical_catalog::DEFAULT_STALE_MS
NONE_U8 = "0xFF"


class TableError(Exception):
    pass


def x10(value) -> int:
    """Decimal number -> x10 fixed point, half away from zero (the rule
    `medical_catalog::fx10` uses)."""
    d = Decimal(str(value)) * 10
    q = int(abs(d).quantize(Decimal(1), rounding=ROUND_HALF_UP))
    return -q if d < 0 else q


MAX_UNIT_TEXT = 8  # msg::MAX_UNIT_TEXT: bytes of a unit string on the wire
GENERATOR_VERSION = 1  # bump when the emitted values change for the same input
DIGEST_SLOT = "@CATALOG_DIGEST@"


def display_safe(s: str) -> str:
    """`vitals_bus::display_safe` / `nxsafe_link::text::display_safe`."""
    return s.replace("\u00b0", "").replace("\u00b5", "u").replace("\u03bc", "u").replace("\u00b7", "-")


def check_unit(owner: str, unit: str) -> None:
    """A unit that does not fit makes every NUMERICS frame unencodable, which
    would lose all numerics, not one."""
    if len(display_safe(unit).encode("utf-8")) > MAX_UNIT_TEXT:
        raise TableError(f"{owner}: unit {unit!r} is longer than {MAX_UNIT_TEXT} bytes on the wire")


def whole(owner: str, field: str, value) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise TableError(f"{owner}: {field} must be an integer, got {value!r}")
    return value


def rust_str(s: str) -> str:
    out = []
    for ch in s:
        if ch in '"\\':
            out.append("\\" + ch)
        elif 0x20 <= ord(ch) < 0x7F:
            out.append(ch)
        else:
            out.append("\\u{%x}" % ord(ch))
    return '"' + "".join(out) + '"'


def opt(value) -> str:
    return "None" if value is None else f"Some({x10(value)})"


def hard_bounds(sid: str, limit: dict) -> str:
    lo, hi = limit.get("lo"), limit.get("hi")
    hard = limit.get("hard")
    if hard is None:
        lo10 = 0 if lo is None else x10(lo)
        hi10 = 0 if hi is None else x10(hi)
        vals = (lo10, lo10, hi10, hi10, False)
    else:
        try:
            vals = (x10(hard["lo_min"]), x10(hard["lo_max"]), x10(hard["hi_min"]), x10(hard["hi_max"]), bool(hard["can_disable"]))
        except KeyError as e:
            raise TableError(f"{sid}: hard bounds lack {e}") from None
        if vals[0] > vals[1] or vals[2] > vals[3]:
            raise TableError(f"{sid}: hard bounds are inverted")
        if lo is not None and not vals[0] <= x10(lo) <= vals[1]:
            raise TableError(f"{sid}: default lo {lo} is outside its hard bounds")
        if hi is not None and not vals[2] <= x10(hi) <= vals[3]:
            raise TableError(f"{sid}: default hi {hi} is outside its hard bounds")
    return (
        f"HardBounds {{ lo_min_x10: {vals[0]}, lo_max_x10: {vals[1]}, hi_min_x10: {vals[2]}, "
        f"hi_max_x10: {vals[3]}, can_disable: {'true' if vals[4] else 'false'} }}"
    )


MAX_ALARM_TEXT = 32  # msg::MAX_ALARM_TEXT
MAX_TECH_TEXT = 24
TECH_CODES = range(1, 14)  # msg::TECH_LEAD_OFF ..= msg::TECH_MAX
CLINICAL_UINTS = {  # field -> (minimum, maximum)
    "asystole_ms": (1, 60_000),
    "apnea_ms": (1, 120_000),
    "limit_delay_ms": (0, 120_000),
    "pause_duration_s": (1, 600),
    "confirm_timeout_s": (5, 600),
    "ap_reset_after_ms": (1000, 600_000),
    "host_boot_grace_ms": (0, 600_000),
    "max_ap_resets": (0, 20),
    "min_alarm_slots": (1, 10),
}


def wire_text(owner: str, text, cap: int) -> str:
    if not isinstance(text, str) or not text:
        raise TableError(f"{owner}: text must be a non-empty string")
    if any(ord(ch) < 0x20 or 0x7F <= ord(ch) < 0xA0 for ch in text):
        raise TableError(f"{owner}: text {text!r} contains a control character")
    if len(text.encode("utf-8")) > cap:
        raise TableError(f"{owner}: text {text!r} is longer than {cap} bytes")
    return text


def prio_of(owner: str, value) -> str:
    if value not in PRIOS:
        raise TableError(f"{owner}: prio must be one of {sorted(PRIOS)}, got {value!r}")
    return PRIOS[value]


def clinical_lines(clinical, ids: list, by_id: dict) -> list:
    """Validates the `clinical` block and renders it.  These are the values
    the medical catalog does not carry; they are DESIGN VALUES until signed."""
    if not isinstance(clinical, dict):
        raise TableError("safety_signals.json: the clinical block is missing")
    signoff = clinical.get("signoff")
    if signoff is not None and not (
        isinstance(signoff, dict) and isinstance(signoff.get("signer"), str) and isinstance(signoff.get("date"), str)
        and signoff["signer"] and signoff["date"]
    ):
        raise TableError("clinical.signoff must be null or {\"signer\": ..., \"date\": ...}")
    signed = "true" if signoff else "false"

    def uint(field):
        lo, hi = CLINICAL_UINTS[field]
        value = clinical.get(field)
        if isinstance(value, bool) or not isinstance(value, int) or not lo <= value <= hi:
            raise TableError(f"clinical.{field} must be an integer in {lo}..={hi}, got {value!r}")
        return value

    def source(field):
        sid = clinical.get(field)
        if sid not in ids:
            raise TableError(f"clinical.{field}: {sid!r} is not a listed signal")
        return ids.index(sid)

    required = clinical.get("required_numerics")
    if not isinstance(required, list) or not required:
        raise TableError("clinical.required_numerics must be a non-empty list")
    for sid in required:
        if sid not in ids or by_id[sid]["kind"] not in ("numeric", "group"):
            raise TableError(f"clinical.required_numerics: {sid!r} is not a listed numeric or group signal")
    if not isinstance(clinical.get("latch_high"), bool):
        raise TableError("clinical.latch_high must be true or false")

    def named(field):
        entry = clinical.get(field)
        if not isinstance(entry, dict):
            raise TableError(f"clinical.{field} must be {{\"prio\": ..., \"text\": ...}}")
        return prio_of(f"clinical.{field}", entry.get("prio")), wire_text(f"clinical.{field}", entry.get("text"), MAX_ALARM_TEXT)

    tech = clinical.get("tech")
    if not isinstance(tech, list) or sorted(t.get("code") for t in tech if isinstance(t, dict)) != list(TECH_CODES):
        raise TableError(f"clinical.tech must list every technical code {TECH_CODES.start}..={TECH_CODES.stop - 1} exactly once")
    tech = sorted(tech, key=lambda t: t["code"])
    asystole, apnea = named("asystole"), named("apnea")

    o = []
    o.append("/// False until the catalog's signer has signed the `clinical` block: the")
    o.append("/// values below are DESIGN VALUES.  A release firmware build must refuse")
    o.append("/// to compile while this is false.")
    o.append(f"pub const CLINICAL_SIGNOFF: bool = {signed};")
    o.append("")
    o.append(f"pub static TECH: [TechDef; {len(tech)}] = [")
    for t in tech:
        owner = f"clinical.tech code {t['code']}"
        o.append(
            f"    TechDef {{ code: {t['code']}, prio: Priority::{prio_of(owner, t.get('prio'))}, "
            f"text: {rust_str(wire_text(owner, t.get('text'), MAX_TECH_TEXT))} }},"
        )
    o.append("];")
    o.append("")
    o.append(f"pub static REQUIRED_NUMERICS: [u16; {len(required)}] = [" + ", ".join(str(ids.index(s)) for s in required) + "];")
    o.append("")
    o.append("pub static TABLE: Table = Table {")
    o.append("    signals: &SIGNALS,")
    o.append("    quantities: &QUANTITIES,")
    o.append("    digest: CATALOG_DIGEST,")
    o.append("    clinical: Clinical {")
    o.append("        signoff: CLINICAL_SIGNOFF,")
    for field in CLINICAL_UINTS:
        o.append(f"        {field}: {uint(field)},")
    o.append(f"        latch_high: {'true' if clinical['latch_high'] else 'false'},")
    o.append(f"        beat_source: {source('beat_source')},")
    o.append(f"        breath_source: {source('breath_source')},")
    o.append("        required_numerics: &REQUIRED_NUMERICS,")
    o.append(f"        asystole_prio: Priority::{asystole[0]},")
    o.append(f"        asystole_text: {rust_str(asystole[1])},")
    o.append(f"        apnea_prio: Priority::{apnea[0]},")
    o.append(f"        apnea_text: {rust_str(apnea[1])},")
    o.append("        tech: &TECH,")
    o.append("    },")
    o.append("};")
    return o


def build(catalog: dict, units: dict, listing: dict) -> str:
    table_version = listing.get("table_version")
    if isinstance(table_version, bool) or not isinstance(table_version, int) or table_version < 1:
        raise TableError("safety_signals.json: table_version must be an integer >= 1")
    ids = listing["signals"]
    if len(set(ids)) != len(ids):
        raise TableError("safety_signals.json: duplicate signal id")
    by_id = {s["id"]: s for s in catalog["signals"]}

    selected, quantities = [], []
    numeric_values = 0
    for sid in ids:
        sig = by_id.get(sid)
        if sig is None:
            raise TableError(f"{sid}: not in the medical catalog")
        if sig.get("placeholder"):
            raise TableError(f"{sid}: is a placeholder signal")
        if sig["kind"] not in KINDS:
            raise TableError(f"{sid}: kind {sig['kind']!r} cannot cross the safety link")
        numeric_values += {"numeric": 1, "group": len(sig.get("parts", [])), "wave": 0}[sig["kind"]]
        q = sig.get("quantity")
        if q is not None and q not in quantities:
            if q not in units["quantities"]:
                raise TableError(f"{sid}: quantity {q!r} is not in units.json")
            quantities.append(q)
        check_unit(sid, sig["unit"])
        selected.append(sig)
    # Fixed capacities of the alarm core (crates/nxsafe-core/src/lib.rs) and
    # of the alarm id scheme.  Beyond them a limit would simply never be
    # evaluated, so the table is refused here instead.
    if len(selected) > 32:
        raise TableError(f"{len(selected)} signals listed; the alarm core holds at most 32")
    total_limits = sum(len(s.get("limits", [])) for s in selected)
    if total_limits > 32:
        raise TableError(f"{total_limits} limits in total; the alarm core holds at most 32")
    for s in selected:
        if len(s.get("limits", [])) > 16:
            raise TableError(f"{s['id']}: more than 16 limits on one signal (alarm ids)")
        if len(s.get("parts", [])) > 3:
            raise TableError(f"{s['id']}: {len(s['parts'])} parts; the alarm core holds at most 3 parts")
    if len(quantities) > 8:
        raise TableError(f"{len(quantities)} unit quantities; the alarm core holds at most 8")
    if numeric_values > MAX_NUMERIC_VALUES:
        raise TableError(f"{numeric_values} numeric values listed; one NUMERICS message carries at most {MAX_NUMERIC_VALUES}")

    o = []
    o.append("// @generated by tools/gen_safety_signal_table.py — do not edit.")
    o.append("// Source: .agents/nexusai/medical/{signals,units}.json + crates/nxsafe-link/safety_signals.json")
    o.append("// Regenerate: make gen-safety-table    Check: make lint-safety-table")
    o.append("// signals: " + ",".join(ids))
    # Everything whose ORDER is a wire value, in one machine-readable line; the
    # append-only checks compare this line between two versions of the file.
    layout = {
        "table_version": table_version,
        "signals": ids,
        "parts": {s["id"]: s["parts"] for s in selected if s.get("parts")},
        "quantities": quantities,
        "alts": {q: list(units["quantities"][q]["alts"]) for q in quantities},
    }
    o.append("// wire: " + json.dumps(layout, sort_keys=True, separators=(",", ":")))
    o.append("")
    o.append("use crate::table::{")
    o.append("    AltDef, Clinical, HardBounds, Kind, LimitDef, Priority, QuantityDef, SignalDef, Table, TechDef,")
    o.append("};")
    o.append("")
    o.append(f"pub const TABLE_VERSION: u32 = {table_version};")
    o.append("")
    o.append("/// SHA-256 over this file as emitted (digest slot blank) and the generator")
    o.append("/// version: it covers every value and every index the wire depends on.")
    o.append("pub const CATALOG_DIGEST: [u8; 32] = [" + DIGEST_SLOT + "];")
    o.append("")
    o.append(f"pub static QUANTITIES: [QuantityDef; {len(quantities)}] = [")
    for q in quantities:
        qd = units["quantities"][q]
        check_unit(f"quantity {q}", qd["base"])
        o.append(f"    QuantityDef {{ name: {rust_str(q)}, base: {rust_str(qd['base'])}, alts: &[")
        # File order is the wire order: a SETTING_UNIT entry names an alt by
        # its index here (and the digest below covers that order).
        for key, alt in qd["alts"].items():
            owner = f"quantity {q} alt {key}"
            check_unit(owner, alt["label"])
            num, den = whole(owner, "num", alt["num"]), whole(owner, "den", alt["den"])
            if den <= 0:
                raise TableError(f"{owner}: den must be positive, got {den}")
            o.append(
                f"        AltDef {{ label: {rust_str(alt['label'])}, num: {num}, den: {den}, "
                f"add_x10: {whole(owner, 'add_x10', alt['add_x10'])}, digits: {whole(owner, 'digits', alt['digits'])} }},"
            )
        o.append("    ] },")
    o.append("];")
    o.append("")
    o.append(f"pub static SIGNALS: [SignalDef; {len(selected)}] = [")
    for idx, sig in enumerate(selected):
        sid = sig["id"]
        parts = sig.get("parts", [])
        q = sig.get("quantity")
        o.append(f"    // {idx}")
        o.append("    SignalDef {")
        o.append(f"        id: {rust_str(sid)}, kind: Kind::{KINDS[sig['kind']]}, label: {rust_str(sig['label'])}, unit: {rust_str(sig['unit'])},")
        o.append(
            f"        digits: {int(sig.get('digits', 0))}, rate_hz: {int(sig.get('rate_hz', 0))}, "
            f"quantity: {NONE_U8 if q is None else quantities.index(q)}, stale_ms: {int(sig.get('stale_ms', DEFAULT_STALE_MS))},"
        )
        o.append("        parts: &[" + ", ".join(rust_str(p) for p in parts) + "],")
        o.append("        limits: &[")
        for limit in sig.get("limits", []):
            part = limit.get("part")
            if part is not None and part not in parts:
                raise TableError(f"{sid}: limit names unknown part {part!r}")
            if limit["prio"] not in PRIOS:
                raise TableError(f"{sid}: unknown priority {limit['prio']!r}")
            o.append(
                f"            LimitDef {{ part: {NONE_U8 if part is None else parts.index(part)}, prio: Priority::{PRIOS[limit['prio']]}, "
                f"lo_x10: {opt(limit.get('lo'))}, hi_x10: {opt(limit.get('hi'))},"
            )
            o.append(f"                hard: {hard_bounds(sid, limit)} }},")
        o.append("        ],")
        o.append("    },")
    o.append("];")
    o.append("")
    o.extend(clinical_lines(listing.get("clinical"), ids, by_id))
    text = "\n".join(o) + "\n"
    # The digest is taken over the emitted table itself, not over the catalog
    # text: two builds that agree on it agree on every value and index that
    # crosses the link (final review I-3).
    digest = hashlib.sha256(f"generator {GENERATOR_VERSION}\n".encode() + text.encode("utf-8")).digest()
    return text.replace(DIGEST_SLOT, ", ".join("0x%02x" % b for b in digest))


def layout_of(text: str):
    """The wire layout a generated file declares, or None."""
    m = re.search(r"^// wire: (.*)$", text, re.MULTILINE)
    if m:
        return json.loads(m.group(1))
    m = re.search(r"^// signals: (.*)$", text, re.MULTILINE)  # files from before the wire line
    if m and m.group(1):
        return {"table_version": 1, "signals": m.group(1).split(",")}
    return None


def append_only_violations(old: dict, new: dict) -> list:
    """What `new` renumbers relative to `old`; empty when it only appends."""
    old_version, new_version = old.get("table_version", 1), new["table_version"]
    if new_version < old_version:
        return [f"table_version went down ({old_version} -> {new_version})"]
    if new_version > old_version:
        return []  # an explicit, wire-visible renumbering

    def kept(was, now):
        return now[: len(was)] == was

    out = []
    if not kept(old["signals"], new["signals"]):
        out.append("the signal list was reordered or shortened")
    if "quantities" in old and not kept(old["quantities"], new["quantities"]):
        out.append("the order of unit quantities changed")
    for sid, parts in old.get("parts", {}).items():
        if not kept(parts, new["parts"].get(sid, [])):
            out.append(f"{sid}: its parts were reordered or removed")
    for q, alts in old.get("alts", {}).items():
        if not kept(alts, new["alts"].get(q, [])):
            out.append(f"quantity {q}: its unit alternatives were reordered or removed")
    return out


def guard_append_only(old_text, new_text: str, against: str) -> None:
    old = layout_of(old_text) if old_text else None
    if old is None:
        return
    found = append_only_violations(old, layout_of(new_text))
    if found:
        raise TableError(
            f"the table is append-only and this renumbers it against {against}: "
            + "; ".join(found)
            + ". These indices are part of the wire protocol and of stored settings. "
            "To renumber on purpose, raise table_version in safety_signals.json."
        )


def table_at_ref(ref: str, out: pathlib.Path):
    """The generated file as committed at `ref`, or None if it is not there."""

    def git(*argv, cwd):
        return subprocess.run(["git", "-C", str(cwd), *argv], capture_output=True, text=True)

    top = git("rev-parse", "--show-toplevel", cwd=out.parent)
    if top.returncode != 0:
        raise TableError(f"--against needs {out} to be inside a git repository")
    top = pathlib.Path(top.stdout.strip()).resolve()
    if git("rev-parse", "--verify", "--quiet", ref + "^{commit}", cwd=top).returncode != 0:
        raise TableError(f"unknown git ref {ref!r}")
    spec = f"{ref}:{out.resolve().relative_to(top).as_posix()}"
    if git("cat-file", "-e", spec, cwd=top).returncode != 0:
        return None
    shown = git("show", spec, cwd=top)
    if shown.returncode != 0:
        raise TableError(f"cannot read {spec}: {shown.stderr.strip()}")
    return shown.stdout


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true", help="exit 1 if the committed table is stale")
    ap.add_argument("--against", metavar="REF", help="also refuse a renumbering relative to the table at this git ref")
    ap.add_argument("--catalog", default=REPO / ".agents/nexusai/medical/signals.json", type=pathlib.Path)
    ap.add_argument("--units", default=REPO / ".agents/nexusai/medical/units.json", type=pathlib.Path)
    ap.add_argument("--list", default=REPO / "crates/nxsafe-link/safety_signals.json", type=pathlib.Path)
    ap.add_argument("--out", default=REPO / "crates/nxsafe-link/src/generated.rs", type=pathlib.Path)
    a = ap.parse_args()

    def load(path):
        return json.loads(path.read_text(encoding="utf-8"))

    try:
        listing = load(a.list)
        text = build(load(a.catalog), load(a.units), listing)
        old = a.out.read_text(encoding="utf-8") if a.out.exists() else None
        if a.against:
            guard_append_only(table_at_ref(a.against, a.out), text, f"git ref {a.against}")
        if a.check:
            if old != text:
                print(f"safety signal table: {a.out} is stale (run `make gen-safety-table`)", file=sys.stderr)
                return 1
            print("safety signal table: up to date" + (f", append-only against {a.against}" if a.against else ""))
            return 0
        guard_append_only(old, text, "the file on disk")
        a.out.write_text(text, encoding="utf-8")
        print(f"safety signal table: wrote {a.out} ({len(listing['signals'])} signals)")
        return 0
    except TableError as e:
        print(f"safety signal table: error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
