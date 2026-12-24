"""Host mirror of the agent world model's manifest checks (2026-12-02).

Mirrors `src/kernel/world_fact.rs` (vocabulary lookup / value typing) and
`src/kernel/world_sim.rs` (`parse_cond`, `parse_effect`, `tool_model`, codes
WM01..WM05) so `make lint-agentic` refuses a tool manifest the device would
refuse.  The Rust host test `shipped_tool_models_fit_vocabulary`
(`tests/world_model_tests.rs`) checks the same shipped data with the real
kernel code; keep the two in step.
"""

from __future__ import annotations

import json
import re
from typing import Any

MAX_ENTRIES = 8
ENTRY_MAX_BYTES = 96
PARAM_RE = re.compile(r"^[a-z0-9_,-]{1,24}$")


class WorldError(Exception):
    def __init__(self, code: str, msg: str) -> None:
        super().__init__(f"{code}: {msg}")
        self.code = code


class Vocab:
    def __init__(self, text: str) -> None:
        d = json.loads(text)
        self.value_bytes = d.get("limits", {}).get("value_bytes", 32)
        self.defs: list[dict[str, Any]] = []
        for f in d["facts"]:
            key = f["key"]
            if "(*)" in key:
                pre, suf = key.split("(*)", 1)
                self.defs.append({"prefix": pre, "suffix": suf, "params": f.get("params", []), "f": f})
            else:
                self.defs.append({"prefix": key, "suffix": None, "params": None, "f": f})

    def lookup(self, key: str) -> "dict[str, Any] | None":
        for d in self.defs:
            if d["suffix"] is None:
                if key == d["prefix"]:
                    return d["f"]
                continue
            if not key.startswith(d["prefix"] + "("):
                continue
            rest = key[len(d["prefix"]) + 1 :]
            close = rest.find(")")
            if close < 0 or rest[close + 1 :] != d["suffix"]:
                continue
            p = rest[:close]
            if not PARAM_RE.fullmatch(p) or (d["params"] and p not in d["params"]):
                return None
            return d["f"]
        return None

    def value_ok(self, f: dict[str, Any], v: str) -> bool:
        t = f["type"]
        if v == "unknown":
            return False
        if t == "bool":
            return v in ("true", "false")
        if t == "count":
            return v.isdigit() and int(v) <= 0xFFFFFFFF
        if t == "enum":
            return v in f["values"]
        if t == "text":
            return 0 < len(v) <= self.value_bytes and all(0x21 <= ord(c) <= 0x7E and c != "=" for c in v)
        return False


def _cond(vocab: Vocab, i: int, s: str) -> str:
    parts = s.split()
    if len(parts) != 3 or parts[1] not in ("=", "!=", ">="):
        raise WorldError("WM01", f"precondition {i} {s!r}: want '<fact> <=|!=|>=> <value>'")
    k, op, v = parts
    f = vocab.lookup(k)
    if f is None:
        raise WorldError("WM02", f"precondition {i}: unknown fact {k!r}")
    if not vocab.value_ok(f, v) or (op == ">=" and f["type"] != "count"):
        raise WorldError("WM01", f"precondition {i} {s!r}: bad value or operator for {f['type']}")
    return k


def _effect(vocab: Vocab, i: int, s: str) -> str:
    parts = s.split()
    if len(parts) < 2:
        raise WorldError("WM03", f"effect {i} {s!r}")
    verb, k, rest = parts[0], parts[1], parts[2:]
    f = vocab.lookup(k)
    if f is None:
        raise WorldError("WM02", f"effect {i}: unknown fact {k!r}")
    ok = (
        (verb == "set" and len(rest) == 2 and rest[0] == "=" and vocab.value_ok(f, rest[1]))
        or (verb in ("clear", "touch") and not rest)
        or (verb == "incr" and len(rest) == 1 and rest[0].isdigit() and f["type"] == "count")
    )
    if not ok:
        raise WorldError("WM03", f"effect {i} {s!r}: want 'set <fact> = <v>' | 'clear <fact>' | 'incr <fact> <n>' | 'touch <fact>'")
    return k


def _entry_ok(s: Any) -> bool:
    return (
        isinstance(s, str)
        and 0 < len(s) <= ENTRY_MAX_BYTES
        and all(0x20 <= ord(c) <= 0x7E and c not in "{}" for c in s)
    )


def check_tool(vocab: "Vocab | None", data: dict[str, Any]) -> None:
    """Raise WorldError (or ValueError for shape errors) if the manifest's
    `preconditions` / `effects` would be refused on the device."""
    if not isinstance(data.get("irreversible", False), bool):
        raise ValueError("irreversible must be a bool")
    pre = data.get("preconditions", [])
    eff = data.get("effects", [])
    if not isinstance(pre, list) or not all(_entry_ok(p) for p in pre):
        raise ValueError("preconditions must be an array of printable strings (<= 96 bytes, no braces)")
    if not isinstance(eff, list):
        raise ValueError("effects must be an array")
    for e in eff:
        if not isinstance(e, dict) or set(e) - {"do", "when"} or not _entry_ok(e.get("do")):
            raise ValueError("each effect is {\"do\": <text>, \"when\": \"now\"|\"eventually\"}")
        if e.get("when", "now") not in ("now", "eventually"):
            raise ValueError("effect when must be 'now' or 'eventually'")
    if len(pre) > MAX_ENTRIES or len(eff) > MAX_ENTRIES:
        # Rust parse_tool refuses this as a shape error before tool_model.
        raise ValueError(f"at most {MAX_ENTRIES} preconditions and {MAX_ENTRIES} effects")
    if (pre or eff) and vocab is None:
        raise WorldError("WM02", "world/facts.json missing but the tool declares preconditions/effects")
    for i, p in enumerate(pre):
        _cond(vocab, i, p)  # type: ignore[arg-type]
    seen: set[str] = set()
    for i, e in enumerate(eff):
        k = _effect(vocab, i, e["do"])  # type: ignore[arg-type]
        if k in seen:
            raise WorldError("WM05", f"effect {i}: second effect on {k!r}")
        seen.add(k)
