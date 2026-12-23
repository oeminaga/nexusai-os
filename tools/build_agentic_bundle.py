#!/usr/bin/env python3
"""Packs .agents/nexusai (tools/skills/prompts/router.json) into the NXAS1
agentic seed archive the kernel embeds via build.rs (src/kernel/agentic_seed.rs)
and overlays onto /etc/agentic at boot.

Boards wipe their filesystem every boot, so the operator-editable defaults in
.agents/nexusai must travel inside the kernel image; this script is the host
side of that pipeline — it validates the data tree against the same rules the
on-device parser (src/kernel/agent_manifest.rs, frontmatter.rs,
plan_template.rs) enforces, then packs it deterministically (sorted paths, no
timestamps) so the archive's bytes — and therefore its pinned SHA-256 — are
reproducible across machines and runs.

See docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §8.

Stdlib only (the Makefile's PYTHON may be a bare python3 with no venv during
a release build). Exit 2 on any validation error, printing one
`path: message` line per error before exiting.
"""
from __future__ import annotations

import math
import argparse
import hashlib
import json
import os
import re
import struct
import sys
from typing import Any

SCHEMA_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "agentic_schema.json")

MAGIC = b"NXAS1\0"


class ValidationError(Exception):
    """A single `path: message` validation failure."""

    def __init__(self, path: str, message: str) -> None:
        super().__init__(f"{path}: {message}")
        self.path = path
        self.message = message


def load_schema() -> dict[str, Any]:
    with open(SCHEMA_PATH, "r", encoding="utf-8") as f:
        return json.load(f)


# Identifier rules come from the shared schema (mirrored by
# src/kernel/agent_manifest.rs NAME_MAX_LEN / ALIAS_MAX_LEN). Tool, skill and
# parameter names are file-backed — `tools/<name>.json`, `skills/<name>/` —
# and EFS2 caps a path component at 32 bytes, hence 24; aliases are never
# file names and keep 32.
# Always `fullmatch`: with `match`, `$` also matches before a trailing
# newline, so an alias "fw\n" would pass here and fail on the device.
_SCHEMA = load_schema()
NAME_RE = re.compile(_SCHEMA["name"]["pattern"])
ALIAS_RE = re.compile(_SCHEMA["alias"]["pattern"])


# ───────────────────────── frontmatter (SKILL.md) ─────────────────────────
# Mirrors the YAML subset parsed by src/kernel/frontmatter.rs: spaces-only
# indentation, a top-level `key:` with no inline value and no indented
# sub-lines is an error, `#` lines are skipped, exactly one nesting level
# (block sequences / flow maps under an indent-2 key).


class Scalar(str):
    pass


def _unquote(s: str) -> str:
    s = s.strip()
    if len(s) >= 2 and ((s[0] == '"' and s[-1] == '"') or (s[0] == "'" and s[-1] == "'")):
        return s[1:-1]
    return s


def _flow_seq(s: str, path: str, ln: int) -> list[str]:
    s = s.strip()
    if not (s.startswith("[") and s.endswith("]")):
        raise ValidationError(path, f"line {ln}: malformed flow sequence")
    inner = s[1:-1].strip()
    if not inner:
        return []
    return [_unquote(x) for x in inner.split(",")]


def _flow_map(s: str, path: str, ln: int) -> dict[str, str]:
    s = s.strip()
    if not (s.startswith("{") and s.endswith("}")):
        raise ValidationError(path, f"line {ln}: malformed flow map")
    inner = s[1:-1]
    out: dict[str, str] = {}
    for part in inner.split(","):
        if ":" not in part:
            raise ValidationError(path, f"line {ln}: malformed flow map entry")
        k, v = part.split(":", 1)
        out[_unquote(k)] = _unquote(v)
    return out


def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def _has_tab_indent(line: str) -> bool:
    for ch in line:
        if ch == "\t":
            return True
        if ch != " ":
            return False
    return False


def split_frontmatter(path: str, text: str) -> tuple[dict[str, Any], str]:
    """Returns (front, body). front values are str | list[str] | dict[str,str]."""
    if text.startswith("---\r\n"):
        rest = text[5:]
    elif text.startswith("---\n"):
        rest = text[4:]
    else:
        raise ValidationError(path, "missing opening --- fence")
    close = None
    for marker in ("\n---\n", "\n---\r\n"):
        idx = rest.find(marker)
        if idx != -1 and (close is None or idx < close[0]):
            close = (idx, marker)
    if close is None:
        raise ValidationError(path, "missing closing --- fence")
    close_idx, _marker = close
    front_text = rest[:close_idx]
    # `after` starts with the closing marker itself ("\n---\n..."), exactly
    # like Rust's `rest.split_at(close)` — strip it the same way split() does.
    after = rest[close_idx:]
    after = after.lstrip("\n")
    if after.startswith("---"):
        after = after[3:]
    body = after.lstrip("\r\n")

    lines = front_text.split("\n")
    front: dict[str, Any] = {}
    order: list[str] = []
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        ln = i + 1
        if line.strip() == "" or line.lstrip().startswith("#"):
            i += 1
            continue
        if _has_tab_indent(line):
            raise ValidationError(path, f"line {ln}: tab indentation unsupported")
        if _indent(line) != 0:
            raise ValidationError(path, f"line {ln}: unexpected indentation")
        if ":" not in line:
            raise ValidationError(path, f"line {ln}: expected 'key: value'")
        k, v = line.split(":", 1)
        key = k.strip()
        if key in front:
            raise ValidationError(path, f"line {ln}: duplicate key {key!r}")
        v = v.strip()
        if v:
            if v.startswith("["):
                value: Any = _flow_seq(v, path, ln)
            elif v.startswith("{"):
                value = _flow_map(v, path, ln)
            else:
                value = Scalar(_unquote(v))
        else:
            seq: list[str] = []
            mp: dict[str, str] = {}
            while i + 1 < n and (_indent(lines[i + 1]) >= 2 or _has_tab_indent(lines[i + 1])):
                i += 1
                sl = lines[i]
                sln = i + 1
                if sl.strip() == "" or sl.lstrip().startswith("#"):
                    continue
                if _has_tab_indent(sl):
                    raise ValidationError(path, f"line {sln}: tab indentation unsupported")
                if _indent(sl) != 2:
                    raise ValidationError(path, f"line {sln}: unsupported nesting")
                t = sl.strip()
                if t.startswith("- "):
                    seq.append(_unquote(t[2:]))
                else:
                    if ":" not in t:
                        raise ValidationError(path, f"line {sln}: expected 'key: value'")
                    sk, sv = t.split(":", 1)
                    sv = sv.strip()
                    if not sv:
                        raise ValidationError(path, f"line {sln}: unsupported nesting")
                    if sv.startswith("{"):
                        mp[sk.strip()] = _flow_map(sv, path, sln)  # type: ignore[assignment]
                    elif sv.startswith("["):
                        mp[sk.strip()] = _flow_seq(sv, path, sln)  # type: ignore[assignment]
                    else:
                        mp[sk.strip()] = Scalar(_unquote(sv))
            if seq and mp:
                raise ValidationError(path, f"line {ln}: unsupported nesting")
            if not seq and not mp:
                raise ValidationError(path, f"line {ln}: key has no value and no nested content")
            value = seq if seq else mp
        front[key] = value
        order.append(key)
        i += 1
    return front, body


# ───────────────────────── planner templates ─────────────────────────
# Mirrors src/kernel/plan_template.rs::scan()/validate().


def scan_placeholders_at(path: str, text: str) -> list[tuple[int, str]]:
    """(start offset, name) of every `{{name}}` in `text`."""
    out: list[tuple[int, str]] = []
    rest = text
    offset = 0
    while True:
        start = rest.find("{{")
        if start == -1:
            break
        after = rest[start + 2 :]
        end = after.find("}}")
        if end == -1:
            remainder = after.strip()[:32]
            raise ValidationError(path, f"unterminated placeholder {{{{{remainder}")
        name = after[:end].strip()
        if name == "":
            raise ValidationError(path, "empty placeholder {{ }}")
        if not re.fullmatch(r"[A-Za-z0-9_]+", name):
            raise ValidationError(path, f"invalid placeholder name {name!r}")
        out.append((offset + start, name))
        offset += start + 2 + end + 2
        rest = after[end + 2 :]
    return out


def validate_template(path: str, key: str, text: str, schema: dict[str, Any]) -> None:
    tmpl_schema = schema["templates"].get(key)
    if tmpl_schema is None:
        raise ValidationError(path, f"unknown template key {key!r}")
    found_at = scan_placeholders_at(path, text)
    found = [name for _, name in found_at]
    allowed = tmpl_schema.get("allowed", [])
    for name in found:
        if name not in allowed:
            raise ValidationError(path, f"placeholder {{{{{name}}}}} not allowed in {key}")
    for required in tmpl_schema.get("required", []):
        if required not in found:
            raise ValidationError(path, f"missing required placeholder {{{{{required}}}}}")
    # Mirrors plan_template.rs::validate's layout anchors: each literal is a
    # line of its own below at least one other line ("\n<lit>\n"), and the
    # per-request placeholders sit below their anchor line so the prompt
    # head above `Tools:` is byte-stable (the KV-prefix cache key).
    anchor_end: dict[str, int] = {}
    for literal in tmpl_schema.get("required_literals", []):
        at = text.find(f"\n{literal}\n")
        if at == -1:
            raise ValidationError(path, f"layout must contain a {literal!r} line")
        anchor_end[literal] = at + len(literal) + 2
    for literal, names in tmpl_schema.get("below", {}).items():
        for start, name in found_at:
            if name in names and start < anchor_end[literal]:
                raise ValidationError(path, f"placeholder {{{{{name}}}}} must sit below the {literal!r} line")


# ───────────────────────── tool manifests ─────────────────────────


def validate_tool(path: str, data: Any, schema: dict[str, Any]) -> dict[str, Any]:
    tool_schema = schema["tool"]
    if not isinstance(data, dict):
        raise ValidationError(path, "root must be a JSON object")
    allowed_keys = set(tool_schema["required"]) | set(tool_schema["optional"])
    for k in data:
        if k not in allowed_keys:
            raise ValidationError(path, f"unknown key {k!r}")
    for k in tool_schema["required"]:
        if k not in data:
            raise ValidationError(path, f"missing required key {k!r}")

    name = data["name"]
    if not isinstance(name, str) or not NAME_RE.fullmatch(name):
        raise ValidationError(path, f"invalid name {name!r}")
    description = data["description"]
    if not isinstance(description, str):
        raise ValidationError(path, "description must be a string")
    tier = data["tier"]
    if tier not in tool_schema["tier"]:
        raise ValidationError(path, f"invalid tier {tier!r}")
    cli_template = data["cli_template"]
    if not isinstance(cli_template, str):
        raise ValidationError(path, "cli_template must be a string")
    # Mirrors agent_manifest.rs TEMPLATE_FORBIDDEN: the rendered template is
    # a console command line, so it must stay one command.
    bad = [c for c in tool_schema["template_forbidden"] if c in cli_template]
    if bad:
        raise ValidationError(path, f"cli_template contains forbidden character(s) {bad!r}")
    # Mirrors agent_manifest.rs template_bytes_ok: printable ASCII only (an
    # ESC or other control byte would reach the operator's terminal).
    if tool_schema.get("template_printable_ascii") and not all(0x20 <= ord(c) <= 0x7E for c in cli_template):
        raise ValidationError(path, "cli_template must be printable ASCII (0x20-0x7E)")
    # Mirrors TEMPLATE_MAX_ARGS: the step renderer fills ONE {arg} slot.
    if cli_template.count("{arg}") > tool_schema["template_max_args"]:
        raise ValidationError(path, f"cli_template has more than {tool_schema['template_max_args']} {{arg}}")

    parameters = data.get("parameters", {})
    if not isinstance(parameters, dict):
        raise ValidationError(path, "parameters must be an object")
    for pname, spec in parameters.items():
        if not NAME_RE.fullmatch(pname):
            raise ValidationError(path, f"invalid parameter name {pname!r}")
        if not isinstance(spec, dict) or "type" not in spec or not isinstance(spec["type"], str):
            raise ValidationError(path, f"parameter {pname!r} missing type")
        if "required" in spec and not isinstance(spec["required"], bool):
            raise ValidationError(path, f"parameter {pname!r} required must be bool")

    takes_arg = "{arg}" in cli_template
    if takes_arg != bool(parameters):
        raise ValidationError(path, "{arg} in cli_template must match presence of parameters")

    plan_step = data.get("plan_step", True)
    if not isinstance(plan_step, bool):
        raise ValidationError(path, "plan_step must be a bool")
    if not isinstance(data.get("egress", False), bool):
        raise ValidationError(path, "egress must be a bool")
    # Mirrors agent_manifest.rs: clause completion may fill ONE required
    # argument of an on-device plan step from the operator's own clause.
    clause_arg = data.get("clause_arg", False)
    if not isinstance(clause_arg, bool):
        raise ValidationError(path, "clause_arg must be a bool")
    if clause_arg and (
        not plan_step
        or data.get("egress", False)
        or len(parameters) != 1
        or not next(iter(parameters.values())).get("required", False)
    ):
        raise ValidationError(
            path, "clause_arg needs exactly one required parameter, plan_step, and no egress"
        )

    examples = data.get("examples", [])
    if not isinstance(examples, list) or not all(isinstance(x, str) for x in examples):
        raise ValidationError(path, "examples must be an array of strings")
    tags = data.get("tags", [])
    if not isinstance(tags, list) or not all(isinstance(x, str) for x in tags):
        raise ValidationError(path, "tags must be an array of strings")
    aliases = data.get("aliases", [])
    if not isinstance(aliases, list) or not all(isinstance(x, str) for x in aliases):
        raise ValidationError(path, "aliases must be an array of strings")
    for a in aliases:
        if not ALIAS_RE.fullmatch(a):
            raise ValidationError(path, f"invalid alias {a!r}")

    return {"name": name, "aliases": aliases}


# ───────────────────────── skill packages ─────────────────────────


def est_tokens(nbytes: int) -> int:
    return nbytes // 4


def validate_skill(path: str, dir_name: str, markdown: str, schema: dict[str, Any]) -> dict[str, Any]:
    skill_schema = schema["skill"]
    if len(markdown.encode("utf-8")) > skill_schema["max_bytes"]:
        raise ValidationError(path, "skill package too large")

    front, body = split_frontmatter(path, markdown)

    allowed_keys = set(skill_schema["required"]) | set(skill_schema["optional"])
    for k in front:
        if k not in allowed_keys:
            raise ValidationError(path, f"unknown key {k!r}")
    for k in skill_schema["required"]:
        if k not in front:
            raise ValidationError(path, f"missing required key {k!r}")

    name = front["name"]
    if not isinstance(name, Scalar) or not NAME_RE.fullmatch(name):
        raise ValidationError(path, f"invalid name {name!r}")
    if name != dir_name:
        raise ValidationError(path, f"name {name!r} does not match directory {dir_name!r}")

    description = front["description"]
    if not isinstance(description, Scalar):
        raise ValidationError(path, "description must be a scalar")

    cost_raw = front["cost_tokens"]
    if not isinstance(cost_raw, Scalar) or not re.fullmatch(r"[0-9]+", cost_raw):
        raise ValidationError(path, "cost_tokens must be a non-negative integer")
    cost_tokens = int(cost_raw)

    inject = front.get("inject", Scalar("on-match"))
    if not isinstance(inject, Scalar) or inject not in skill_schema["inject"]:
        raise ValidationError(path, f"invalid inject {inject!r}")

    tier = front.get("tier", Scalar("staged"))
    if not isinstance(tier, Scalar) or tier not in schema["tool"]["tier"]:
        raise ValidationError(path, f"invalid tier {tier!r}")

    for key in ("examples", "tags"):
        if key in front and not isinstance(front[key], list):
            raise ValidationError(path, f"{key} must be a sequence")

    if "params" in front:
        params = front["params"]
        if not isinstance(params, dict):
            raise ValidationError(path, "params must be a map")
        for pname, spec in params.items():
            if not isinstance(spec, dict) or "type" not in spec:
                raise ValidationError(path, f"param {pname!r} missing type")

    body_bytes = len(body.encode("utf-8"))
    if est_tokens(body_bytes) > cost_tokens:
        raise ValidationError(
            path,
            f"cost_tokens {cost_tokens} too low for body (est {est_tokens(body_bytes)} tokens)",
        )

    open_idx = body.find("```json")
    if open_idx == -1:
        raise ValidationError(path, "missing ```json DAG block")
    after = body[open_idx + len("```json") :]
    close_idx = after.find("```")
    if close_idx == -1:
        raise ValidationError(path, "unterminated ```json DAG block")
    dag_json = after[:close_idx].strip()
    if "```json" in after[close_idx + 3 :]:
        raise ValidationError(path, "more than one ```json DAG block")

    validate_dag(path, dag_json, skill_schema["dag"])

    return {"name": name}


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for k, v in pairs:
        if k in out:
            raise ValueError(f"duplicate key {k!r}")
        out[k] = v
    return out


def _dag_string(path: str, what: str, v: Any, max_len: int) -> str:
    """Mirrors taskgraph.rs Cursor::string: a non-empty printable-ASCII
    string of at most max_len (decoded) bytes."""
    if not isinstance(v, str):
        raise ValidationError(path, f"DAG {what} must be a string")
    if v == "":
        raise ValidationError(path, f"DAG {what} must not be empty")
    if not all(0x20 <= ord(c) <= 0x7E for c in v):
        raise ValidationError(path, f"DAG {what} has a non-printable or non-ASCII character")
    if len(v) > max_len:
        raise ValidationError(path, f"DAG {what} longer than {max_len} bytes")
    return v


def validate_dag(path: str, dag_json: str, rules: dict[str, Any]) -> None:
    """Mirrors src/kernel/taskgraph.rs::parse_manifest, the strict parser the
    device runs on every skill at registry load: a skill that passed a plain
    json.loads here used to fail the BOOT instead of the build (final review
    2026-10-11). Cycles are not checked: parse_manifest does not check them
    either (taskgraph::plan does, at run time)."""
    if len(dag_json.encode("utf-8")) > rules["max_bytes"]:
        raise ValidationError(path, "DAG manifest too large")
    # The device grammar accepts only the escapes \" \\ \/ in strings.
    i = 0
    while i < len(dag_json):
        if dag_json[i] == "\\":
            if i + 1 >= len(dag_json) or dag_json[i + 1] not in '"\\/':
                raise ValidationError(path, "DAG manifest uses an unsupported string escape")
            i += 2
            continue
        i += 1
    try:
        dag = json.loads(dag_json, object_pairs_hook=_reject_duplicate_keys)
    except (json.JSONDecodeError, ValueError) as e:
        raise ValidationError(path, f"invalid DAG JSON: {e}") from e
    if not isinstance(dag, dict):
        raise ValidationError(path, "DAG manifest must be an object")
    for k in dag:
        if k not in rules["manifest_keys"]:
            raise ValidationError(path, f"unknown DAG manifest key {k!r}")
    if "name" not in dag:
        raise ValidationError(path, "DAG manifest missing name")
    _dag_string(path, "name", dag["name"], rules["max_name"])
    steps = dag.get("steps")
    if not isinstance(steps, list):
        raise ValidationError(path, "DAG manifest must have a 'steps' array")
    if not steps:
        raise ValidationError(path, "DAG steps empty")
    if len(steps) > rules["max_steps"]:
        raise ValidationError(path, f"DAG has more than {rules['max_steps']} steps")
    ids: list[str] = []
    for n, step in enumerate(steps):
        where = f"step {n}"
        if not isinstance(step, dict):
            raise ValidationError(path, f"DAG {where} must be an object")
        for k in step:
            if k not in rules["step_keys"]:
                raise ValidationError(path, f"DAG {where}: unknown step key {k!r}")
        if "id" not in step:
            raise ValidationError(path, f"DAG {where} missing id")
        if "cmd" not in step:
            raise ValidationError(path, f"DAG {where} missing cmd")
        sid = _dag_string(path, f"{where} id", step["id"], rules["max_id"])
        if not re.fullmatch(r"[A-Za-z0-9_-]+", sid):
            raise ValidationError(path, f"DAG {where}: invalid id character in {sid!r}")
        cmd = _dag_string(path, f"{where} cmd", step["cmd"], rules["max_cmd"])
        first = cmd.split()[0] if cmd.split() else ""
        if first == rules["forbidden_first_token"]:
            raise ValidationError(path, f"DAG {where}: dag steps may not invoke dag")
        if "expect" in step:
            _dag_string(path, f"{where} expect", step["expect"], rules["max_expect"])
        if "retries" in step:
            r = step["retries"]
            # The device reads a bare unsigned integer: no bool, float or sign.
            if not isinstance(r, int) or isinstance(r, bool) or r < 0 or r > rules["max_retries"]:
                raise ValidationError(path, f"DAG {where}: retries must be an integer in [0, {rules['max_retries']}]")
        needs = step.get("needs", [])
        if not isinstance(needs, list):
            raise ValidationError(path, f"DAG {where}: needs must be an array")
        if len(needs) > rules["max_needs"]:
            raise ValidationError(path, f"DAG {where}: more than {rules['max_needs']} needs")
        for want in needs:
            _dag_string(path, f"{where} needs entry", want, rules["max_id"])
        if sid in ids:
            raise ValidationError(path, f"DAG {where}: duplicate id {sid!r}")
        ids.append(sid)
    for n, step in enumerate(steps):
        for want in step.get("needs", []):
            if want not in ids:
                raise ValidationError(path, f"DAG step {n}: needs unknown id {want!r}")


# ───────────────────────── router.json ─────────────────────────


# Router keys that mirror a Rust `usize` (src/kernel/agent_manifest.rs's
# `uint()` helper: `f != libm::floorf(f)` is rejected) — a fractional value
# here would silently truncate on the device instead of being caught here.
ROUTER_INTEGER_KEYS = frozenset(
    {"k", "widen", "min_hits", "max_always_skills", "prompt_budget_tokens", "skill_body_budget_tokens"}
)


def _is_integral_number(v: Any) -> bool:
    if isinstance(v, bool):
        return False
    if isinstance(v, int):
        return True
    if isinstance(v, float):
        return v.is_integer()
    return False


def validate_router(path: str, data: Any, schema: dict[str, Any]) -> None:
    router_schema = schema["router"]
    if not isinstance(data, dict):
        raise ValidationError(path, "root must be a JSON object")
    for k in data:
        if k not in router_schema["required"] and k not in router_schema.get("optional", []):
            raise ValidationError(path, f"unknown key {k!r}")
    for k in router_schema["required"]:
        if k not in data:
            raise ValidationError(path, f"missing required key {k!r}")

    ranges = router_schema["ranges"]
    for key, (lo, hi) in ranges.items():
        v = data[key]
        if not isinstance(v, (int, float)) or isinstance(v, bool):
            raise ValidationError(path, f"{key} must be a number")
        if key in ROUTER_INTEGER_KEYS and not _is_integral_number(v):
            raise ValidationError(path, f"{key} must be an integer")
        if v < lo or v > hi:
            raise ValidationError(path, f"{key} out of range [{lo}, {hi}]")
    min_hits = data["min_hits"]
    k = data["k"]
    if (
        not isinstance(min_hits, (int, float))
        or isinstance(min_hits, bool)
        or not _is_integral_number(min_hits)
        or min_hits < 1
        or min_hits > k
    ):
        raise ValidationError(path, "min_hits must be in [1, k]")
    stopwords = data["stopwords"]
    if not isinstance(stopwords, list) or not all(isinstance(x, str) for x in stopwords):
        raise ValidationError(path, "stopwords must be an array of strings")
    # Mirrors agent_manifest.rs: optional, lower-case first words of a clause
    # that asks for a report of earlier steps, not an action.
    report_terms = data.get("report_terms", [])
    if not isinstance(report_terms, list) or not all(
        isinstance(x, str) and x and x == x.lower() and " " not in x for x in report_terms
    ):
        raise ValidationError(path, "report_terms must be an array of lower-case words")


TEMPLATE_KEY_BY_STEM = {
    "system": "planner.system",
    "schema": "planner.schema",
    "rules": "planner.rules",
    "example": "planner.example",
    "layout": "planner.layout",
}


# ───────────────────────── medical/ data directory ─────────────────────────
# Medical GUI phase 1 (spec 2026-11-04-medical-gui-templates-design.md §1, §5):
# `medical/signals.json` (signal catalog), `medical/scenarios/<n>.json`
# (simulator scenarios) and `medical/presets/<n>.{nxui,json}` (window presets
# + manifest) ride the same NXAS1 archive, so the seed overlay installs them
# under /etc/agentic/medical/ with .seed-shas operator-edit protection and the
# audited agentic/* write path.  agentic_seed.rs treats entries generically
# (create_dir_path on the parent), so no kernel change is needed for the
# overlay itself; the Rust parsers land in later tasks.  The directory is
# optional.  A catalog limit is a PLACEHOLDER (`placeholder: true`, unreviewed)
# or reviewed (`placeholder: false`); reviewed limits are accepted only under a
# well-formed top-level `signoff` record {signer, date, scope} (spec §4a;
# clinical sign-off 2026-11-06).  The flag is mandatory and boolean per signal.
# Names are capped at 24 chars (EFS2 32-byte path component).


def _is_num(v: Any) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def _med_json(rel: str, raw: bytes, max_bytes: int) -> Any:
    if len(raw) > max_bytes:
        raise ValidationError(rel, f"too large ({len(raw)} > {max_bytes} bytes)")
    try:
        return json.loads(raw.decode("utf-8"), object_pairs_hook=_reject_duplicate_keys)
    except UnicodeDecodeError as e:
        raise ValidationError(rel, f"invalid UTF-8: {e}")
    except json.JSONDecodeError as e:
        raise ValidationError(rel, f"invalid JSON: {e}")


def _validate_signal(rel: str, sig: Any, med: dict[str, Any], id_re: "re.Pattern[str]") -> str:
    if not isinstance(sig, dict):
        raise ValidationError(rel, "signal entry must be an object")
    sid = sig.get("id")
    if not isinstance(sid, str) or not id_re.fullmatch(sid):
        raise ValidationError(rel, f"signal id {sid!r} must match {med['signal_id_pattern']}")
    where = f"signal {sid!r}"
    kind = sig.get("kind")
    if kind not in med["kinds"]:
        raise ValidationError(rel, f"{where}: kind {kind!r} must be one of {med['kinds']}")
    # unit may be "" (BIS is a dimensionless index); label may not.
    if not isinstance(sig.get("unit"), str):
        raise ValidationError(rel, f"{where}: unit must be a string")
    if not isinstance(sig.get("label"), str) or not sig["label"]:
        raise ValidationError(rel, f"{where}: label must be a non-empty string")
    if sig.get("color") not in med["colors"]:
        raise ValidationError(rel, f"{where}: color {sig.get('color')!r} must be one of {med['colors']}")
    if not isinstance(sig.get("placeholder"), bool):
        raise ValidationError(rel, f"{where}: placeholder must be true (unreviewed) or false (signed off)")
    allowed = {"id", "kind", "unit", "label", "color", "placeholder", "stale_ms", "limits"}
    if kind == "wave":
        allowed |= {"rate_hz", "range", "quantity"}
        lo, hi = med["rate_hz"]
        r = sig.get("rate_hz")
        if not _is_num(r) or int(r) != r or not lo <= r <= hi:
            raise ValidationError(rel, f"{where}: wave requires integer rate_hz in {lo}..{hi}")
        rng = sig.get("range")
        if rng is not None and not (isinstance(rng, list) and len(rng) == 2 and all(_is_num(x) for x in rng) and rng[0] < rng[1]):
            raise ValidationError(rel, f"{where}: range must be [lo, hi] with lo < hi")
    elif kind == "state":
        # Phase 3 (2026-11-05): a categorical code with a code -> label map,
        # carried as a numeric on the bus (mirrors medical_catalog.rs).
        allowed |= {"map"}
        m = sig.get("map")
        if not isinstance(m, dict) or not m:
            raise ValidationError(rel, f"{where}: state requires a map of code -> label")
        for code, lab in m.items():
            if not (isinstance(code, str) and code.isdigit() and 0 <= int(code) <= 99):
                raise ValidationError(rel, f"{where}: map keys must be integer codes 0..99")
            if not (isinstance(lab, str) and 1 <= len(lab) <= 16):
                raise ValidationError(rel, f"{where}: map labels must be 1..16 chars")
    elif kind in ("table", "frame"):
        pass
    elif kind == "group":
        allowed |= {"parts", "cycle_s", "quantity"}
        parts = sig.get("parts")
        if not (isinstance(parts, list) and parts and all(isinstance(x, str) and id_re.fullmatch(x) for x in parts) and len(set(parts)) == len(parts)):
            raise ValidationError(rel, f"{where}: group requires parts (unique non-empty list of names)")
    else:
        allowed |= {"digits", "cycle_s", "quantity"}
        d = sig.get("digits")
        if d is not None and not (_is_num(d) and int(d) == d and med["digits"][0] <= d <= med["digits"][1]):
            raise ValidationError(rel, f"{where}: digits must be an integer in {med['digits'][0]}..{med['digits'][1]}")
    extra = sorted(set(sig) - allowed)
    if extra:
        raise ValidationError(rel, f"{where}: unknown or misplaced key(s) {extra}")
    qt = sig.get("quantity")
    if qt is not None and (not isinstance(qt, str) or not id_re.fullmatch(qt)):
        raise ValidationError(rel, f"{where}: bad-quantity: quantity must be an identifier")
    cs = sig.get("cycle_s")
    if cs is not None and not (_is_num(cs) and math.isfinite(cs) and int(cs) == cs and 1 <= cs <= 86400):
        raise ValidationError(rel, f"{where}: bad-cycle: cycle_s must be an integer in 1..86400")
    sm = sig.get("stale_ms")
    if sm is not None and not (_is_num(sm) and int(sm) == sm and sm > 0):
        raise ValidationError(rel, f"{where}: stale_ms must be a positive integer")
    limits = sig.get("limits")
    if limits is not None:
        if not isinstance(limits, list):
            raise ValidationError(rel, f"{where}: limits must be a list")
        for lim in limits:
            if not isinstance(lim, dict) or not set(lim) <= {"lo", "hi", "prio", "part"}:
                raise ValidationError(rel, f"{where}: limit entries take only lo, hi, prio, part")
            if lim.get("prio") not in med["priorities"]:
                raise ValidationError(rel, f"{where}: limit prio must be one of {med['priorities']}")
            if "lo" not in lim and "hi" not in lim:
                raise ValidationError(rel, f"{where}: limit needs lo and/or hi")
            if not all(_is_num(lim[k]) for k in ("lo", "hi") if k in lim):
                raise ValidationError(rel, f"{where}: limit lo/hi must be numbers")
            if "lo" in lim and "hi" in lim and lim["lo"] > lim["hi"]:
                raise ValidationError(rel, f"{where}: limit lo exceeds hi")
            # A limit nothing displays is refused (final review I7,
            # 2026-11-04; same codes as medical_catalog.rs): waves have no
            # single value, groups only check per-part limits.
            # A limit nothing displays is refused (final review I7,
            # 2026-11-04; same codes as medical_catalog.rs): waves have no
            # single value, states are categorical, tables are not scalar,
            # groups only check per-part limits.
            if kind not in ("numeric", "group"):
                raise ValidationError(rel, f"{where}: bad-limit: only numeric/group signals carry limits")
            if kind == "group" and "part" not in lim:
                raise ValidationError(rel, f"{where}: bad-part: a group limit must name one of the group's parts")
            # `part` (extension, group signals only): which member the limit
            # applies to, e.g. nibp sys vs map.
            if "part" in lim and not (kind == "group" and lim["part"] in sig["parts"]):
                raise ValidationError(rel, f"{where}: bad-part: limit part {lim['part']!r} must name one of the group's parts")
    return sid


def _validate_units(rel: str, doc: Any, known: "dict[str, dict[str, Any]]", med: dict[str, Any], id_re: "re.Pattern[str]") -> None:
    """units.json (settings design 2026-11-06).  Mirrors medical_units.rs
    Units::parse rule for rule: exact keys everywhere (a typo'd key must not be
    silently ignored in a table that decides what a clinical number means),
    integer factors, and a cross-check that every signal `quantity` exists here
    and that the signal's catalog unit is that quantity's base."""
    def exact(obj: Any, keys: "set[str]", what: str) -> None:
        if not isinstance(obj, dict):
            raise ValidationError(rel, f"{what}: must be an object")
        for k in obj:
            if k not in keys:
                raise ValidationError(rel, f"{what}: unknown key {k!r}")
        for k in sorted(keys):
            if k not in obj:
                raise ValidationError(rel, f"{what}: missing key {k!r}")

    def bounded(v: Any, lo: int, hi: int, what: str) -> int:
        if isinstance(v, bool) or not _is_num(v) or int(v) != v or not lo <= v <= hi:
            raise ValidationError(rel, f"{what}: must be an integer in {lo}..{hi}")
        return int(v)

    exact(doc, {"version", "quantities"}, "units.json")
    if doc["version"] != 1:
        raise ValidationError(rel, "units.json: version must be 1")
    qs = doc["quantities"]
    if not isinstance(qs, dict) or not qs:
        raise ValidationError(rel, "units.json: quantities must be a non-empty object")
    bases: dict[str, str] = {}
    for name, q in qs.items():
        if not id_re.fullmatch(name):
            raise ValidationError(rel, f"quantity {name!r}: bad name")
        exact(q, {"base", "alts"}, name)
        if not isinstance(q["base"], str) or not q["base"]:
            raise ValidationError(rel, f"{name}: base must be a string")
        bases[name] = q["base"]
        alts = q["alts"]
        if not isinstance(alts, dict) or not 1 <= len(alts) <= 4:
            raise ValidationError(rel, f"{name}: alts must hold 1..4 units")
        for key, alt in alts.items():
            what = f"{name}.{key}"
            if not id_re.fullmatch(key):
                raise ValidationError(rel, f"{name}: bad alt {key!r}")
            exact(alt, {"label", "num", "den", "add_x10", "digits"}, what)
            if not isinstance(alt["label"], str) or not 1 <= len(alt["label"].encode("utf-8")) <= 8:
                raise ValidationError(rel, f"{what}: label must be 1..8 bytes")
            bounded(alt["num"], 1, 1_000_000, f"{what}.num")
            bounded(alt["den"], 1, 1_000_000, f"{what}.den")
            bounded(alt["add_x10"], -100_000, 100_000, f"{what}.add_x10")
            bounded(alt["digits"], 0, 1, f"{what}.digits")
    for sid, sig in known.items():
        q = sig.get("quantity")
        if q is None:
            continue
        if q not in bases:
            raise ValidationError(rel, f"{sid}: bad-quantity: quantity {q!r} is not in units.json")
        if sig["unit"] != bases[q]:
            raise ValidationError(rel, f"{sid}: unit-mismatch: unit {sig['unit']!r} is not the base {bases[q]!r} of quantity {q!r}")


def _validate_settings_schema(rel: str, doc: Any, units_doc: Any, scenario_names: "set[str]", med: dict[str, Any]) -> None:
    """settings_schema.json (settings design 2026-11-06).  Mirrors
    medical_settings.rs Schema::parse and adds the cross-checks the kernel
    cannot make from one file: every `units.<quantity>` key names a quantity in
    units.json whose non-base values are alts of it, and scenario defaults name
    a shipped scenario."""
    name_re = re.compile(med["name_pattern"])
    key_re = re.compile(r"^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*$")
    val_re = re.compile(r"^[a-z0-9]{1,8}$")

    def exact(obj: Any, keys: "set[str]", what: str) -> None:
        if not isinstance(obj, dict):
            raise ValidationError(rel, f"{what}: must be an object")
        for k in obj:
            if k not in keys:
                raise ValidationError(rel, f"{what}: unknown key {k!r}")
        for k in sorted(keys):
            if k not in obj:
                raise ValidationError(rel, f"{what}: missing key {k!r}")

    exact(doc, {"version", "keys"}, "settings_schema.json")
    if doc["version"] != 1 or not isinstance(doc["keys"], list) or not doc["keys"]:
        raise ValidationError(rel, "settings_schema.json: version must be 1 and keys a non-empty list")
    seen: set[str] = set()
    for spec in doc["keys"]:
        if not isinstance(spec, dict):
            raise ValidationError(rel, "key entry must be an object")
        key = spec.get("key")
        if not isinstance(key, str) or len(key) > 32 or not key_re.fullmatch(key):
            raise ValidationError(rel, f"bad key name {key!r}")
        if key in seen:
            raise ValidationError(rel, f"duplicate key {key!r}")
        seen.add(key)
        kind = spec.get("kind")
        if kind == "enum":
            is_unit = key.startswith("units.")
            exact(spec, {"key", "kind", "values", "default"} | ({"base"} if is_unit else set()), key)
            vals = spec["values"]
            if not isinstance(vals, list) or not 1 <= len(vals) <= 8 or not all(isinstance(v, str) and val_re.fullmatch(v) for v in vals) or len(set(vals)) != len(vals):
                raise ValidationError(rel, f"{key}: values must be 1..8 distinct short tokens")
            if spec["default"] not in vals:
                raise ValidationError(rel, f"{key}: default {spec['default']!r} is not one of the values")
            if is_unit:
                if spec["base"] not in vals:
                    raise ValidationError(rel, f"{key}: base {spec['base']!r} is not one of the values")
                quantity = key[len("units."):]
                qs = (units_doc or {}).get("quantities", {}) if isinstance(units_doc, dict) else {}
                if quantity not in qs:
                    raise ValidationError(rel, f"{key}: quantity {quantity!r} is not in units.json")
                for v in vals:
                    if v != spec["base"] and v not in qs[quantity]["alts"]:
                        raise ValidationError(rel, f"{key}: value {v!r} is not an alt of {quantity!r} in units.json")
        elif kind in ("scenario", "scenario_or_empty"):
            exact(spec, {"key", "kind", "default"}, key)
            d = spec["default"]
            if not isinstance(d, str) or (d == "" and kind == "scenario") or (d != "" and not name_re.fullmatch(d)):
                raise ValidationError(rel, f"{key}: bad default {d!r}")
            if d != "" and d not in scenario_names:
                raise ValidationError(rel, f"{key}: default scenario {d!r} is not shipped")
        elif kind == "limit":
            exact(spec, {"key", "kind"}, key)
        else:
            raise ValidationError(rel, f"{key}: kind {kind!r} must be enum|scenario|scenario_or_empty|limit")


def _validate_medical(source: str, schema: dict[str, Any], errors: list[ValidationError]) -> list[tuple[str, bytes]]:
    med = schema["medical"]
    root = os.path.join(source, "medical")
    entries: list[tuple[str, bytes]] = []
    if not os.path.isdir(root):
        return entries
    id_re = re.compile(med["signal_id_pattern"])
    name_re = re.compile(med["name_pattern"])
    max_name = med["max_name"]

    def name_error(rel: str, stem: str) -> "ValidationError | None":
        if len(stem) > max_name:
            return ValidationError(rel, f"name too long ({len(stem)} > {max_name} chars before the extension; EFS2 path component cap)")
        if not name_re.fullmatch(stem):
            return ValidationError(rel, f"name {stem!r} must match {med['name_pattern']} (max {max_name})")
        return None

    # signals.json
    known: dict[str, dict[str, Any]] = {}
    sig_rel = "medical/signals.json"
    sig_path = os.path.join(root, "signals.json")
    if os.path.isfile(sig_path):
        try:
            with open(sig_path, "rb") as fh:
                raw = fh.read()
            doc = _med_json(sig_rel, raw, med["signals_max_bytes"])
            if not isinstance(doc, dict) or not {"version", "signals"} <= set(doc) <= {"version", "signals", "signoff"} or doc["version"] != 1 or not isinstance(doc["signals"], list):
                raise ValidationError(sig_rel, 'must be {"version": 1, "signals": [...]} plus an optional "signoff"')
            signoff = doc.get("signoff")
            if "signoff" in doc:
                if not isinstance(signoff, dict) or set(signoff) != {"signer", "date", "scope"}:
                    raise ValidationError(sig_rel, "signoff must be exactly {signer, date, scope}")
                for k, mx in (("signer", 80), ("date", 10), ("scope", 200)):
                    v = signoff[k]
                    if not isinstance(v, str) or not v or len(v.encode()) > mx or any(ord(c) < 32 for c in v):
                        raise ValidationError(sig_rel, f"signoff {k} must be short non-empty text")
                if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", signoff["date"]):
                    raise ValidationError(sig_rel, "signoff date must be YYYY-MM-DD")
            for sig in doc["signals"]:
                sid = _validate_signal(sig_rel, sig, med, id_re)
                if sig["placeholder"] is False and signoff is None:
                    raise ValidationError(sig_rel, f"signal {sid!r}: reviewed limits (placeholder false) need a signoff record")
                if sid in known:
                    raise ValidationError(sig_rel, f"duplicate signal id {sid!r}")
                known[sid] = sig
            entries.append((sig_rel, raw))
        except ValidationError as e:
            errors.append(e)
            known = {}
    else:
        errors.append(ValidationError(sig_rel, "missing (medical/ requires a signal catalog)"))
    catalog_ok = os.path.isfile(sig_path) and not any(e.path == sig_rel for e in errors)

    # units.json: required exactly when a signal carries a `quantity` tag.
    units_rel = "medical/units.json"
    units_path = os.path.join(root, "units.json")
    units_doc: Any = None
    if os.path.isfile(units_path):
        try:
            with open(units_path, "rb") as fh:
                raw = fh.read()
            units_doc = _med_json(units_rel, raw, med["units_max_bytes"])
            _validate_units(units_rel, units_doc, known, med, id_re)
            entries.append((units_rel, raw))
        except ValidationError as e:
            errors.append(e)
    elif any("quantity" in sig for sig in known.values()):
        errors.append(ValidationError(units_rel, "missing (signals carry `quantity` tags, so units.json is required)"))

    # settings_schema.json (optional: the device falls back to built-in defaults
    # of nothing - Settings are simply absent - when it is missing).
    schema_rel = "medical/settings_schema.json"
    schema_path = os.path.join(root, "settings_schema.json")
    if os.path.isfile(schema_path):
        try:
            with open(schema_path, "rb") as fh:
                raw = fh.read()
            scen_dir = os.path.join(root, "scenarios")
            names = {f[:-5] for f in os.listdir(scen_dir) if f.endswith(".json")} if os.path.isdir(scen_dir) else set()
            _validate_settings_schema(schema_rel, _med_json(schema_rel, raw, med["settings_schema_max_bytes"]), units_doc, names, med)
            entries.append((schema_rel, raw))
        except ValidationError as e:
            errors.append(e)

    # edit_lexicon.json (phase 2b Task 3, spec §7): the words→ops synonym/verb
    # table.  Mirrors medical_intent.rs Lexicon::parse — every signal id the
    # lexicon names must exist in the catalog, or a typo'd synonym would
    # silently never match on device.
    lex_rel = "medical/edit_lexicon.json"
    lex_path = os.path.join(root, "edit_lexicon.json")
    if os.path.isfile(lex_path):
        try:
            with open(lex_path, "rb") as fh:
                raw = fh.read()
            doc = _med_json(lex_rel, raw, med["lexicon_max_bytes"])
            if not isinstance(doc, dict) or doc.get("version") != 1:
                raise ValidationError(lex_rel, 'must be {"version": 1, ...}')
            allowed = {"version", "signals", "ambiguous", "verbs", "wave_for",
                       "lead_words", "generic", "route_words", "arg_words",
                       "start_words", "stop_words", "sim_words",
                       "live_words", "screen_words"}
            extra = sorted(set(doc) - allowed)
            if extra:
                raise ValidationError(lex_rel, f"unknown key(s) {extra}")

            def word_map(key: str) -> dict[str, list[str]]:
                m = doc.get(key, {})
                if not isinstance(m, dict):
                    raise ValidationError(lex_rel, f"{key} must be an object of word lists")
                out: dict[str, list[str]] = {}
                for k, v in m.items():
                    if not (isinstance(v, list) and all(isinstance(w, str) and 1 <= len(w) <= 40 for w in v)):
                        raise ValidationError(lex_rel, f"{key}.{k} must be a list of words (1..40 chars)")
                    out[k] = v
                return out

            signals_map = word_map("signals")
            verbs_map = word_map("verbs")
            wave_map = doc.get("wave_for", {})
            ambiguous_map = doc.get("ambiguous", {})
            for key, m in (("wave_for", wave_map), ("ambiguous", ambiguous_map)):
                if not isinstance(m, dict) or not all(
                        isinstance(k, str) and isinstance(v, str) for k, v in m.items()):
                    raise ValidationError(lex_rel, f"{key} must be an object of word: signal-id")
            extra_verbs = sorted(set(verbs_map) - {"add", "remove", "bigger", "smaller", "top"})
            if extra_verbs:
                raise ValidationError(lex_rel, f"unknown verb group(s) {extra_verbs}")
            for key in ("lead_words", "generic", "route_words", "arg_words",
                       "start_words", "stop_words", "sim_words",
                       "live_words", "screen_words"):
                v = doc.get(key, [])
                if not (isinstance(v, list) and all(isinstance(w, str) and 1 <= len(w) <= 40 for w in v)):
                    raise ValidationError(lex_rel, f"{key} must be a list of words (1..40 chars)")
            if catalog_ok:
                for sid in signals_map:
                    if sid not in known:
                        raise ValidationError(lex_rel, f"signals names unknown signal {sid!r}")
                for sid, w in wave_map.items():
                    if sid not in known:
                        raise ValidationError(lex_rel, f"wave_for names unknown signal {sid!r}")
                    if w not in known:
                        raise ValidationError(lex_rel, f"wave_for.{sid} names unknown wave {w!r}")
                    if known[w]["kind"] != "wave":
                        raise ValidationError(lex_rel, f"wave_for.{sid}: {w!r} is not a wave signal")
                for word, sid in ambiguous_map.items():
                    if sid not in known:
                        raise ValidationError(lex_rel, f"ambiguous.{word} names unknown signal {sid!r}")
            entries.append((lex_rel, raw))
        except ValidationError as e:
            errors.append(e)

    # scenarios/<name>.json
    sc_dir = os.path.join(root, "scenarios")
    if os.path.isdir(sc_dir):
        for fname in sorted(os.listdir(sc_dir)):
            rel = f"medical/scenarios/{fname}"
            try:
                if not fname.endswith(".json"):
                    raise ValidationError(rel, "scenario files must end in .json")
                stem = fname[: -len(".json")]
                ne = name_error(rel, stem)
                if ne:
                    raise ne
                with open(os.path.join(sc_dir, fname), "rb") as fh:
                    raw = fh.read()
                doc = _med_json(rel, raw, med["scenario_max_bytes"])
                if not isinstance(doc, dict) or not isinstance(doc.get("signals"), dict):
                    raise ValidationError(rel, "scenario must be an object with a signals object")
                if doc.get("name") != stem:
                    raise ValidationError(rel, f"scenario name must equal the file stem {stem!r}")
                def arity(sid: str) -> int:
                    sig = known[sid]
                    return len(sig["parts"]) if sig["kind"] == "group" else 1

                def values(v: Any) -> "int | None":
                    return 1 if _is_num(v) else len(v) if isinstance(v, list) else None

                if catalog_ok:
                    for k, v in doc["signals"].items():
                        if k not in known:
                            raise ValidationError(rel, f"scenario references unknown signal {k!r}")
                        # Group arity (final review I8, 2026-11-04; mirrors
                        # Sim::new): the bus ignores a wrong-arity publish,
                        # so such a signal would silently never show.
                        if known[k]["kind"] != "wave" and values(v) != arity(k):
                            raise ValidationError(rel, f"bad-scenario: signal {k!r} has {values(v)} value(s), catalog has {arity(k)}")
                # loop_s (Task 10, demo mode; mirrors Scenario::parse bad-loop).
                if "loop_s" in doc:
                    ls = doc["loop_s"]
                    if isinstance(ls, bool) or not isinstance(ls, (int, float)) or not math.isfinite(ls) or ls != int(ls) or not 30 <= ls <= 3600:
                        raise ValidationError(rel, "bad-loop: loop_s must be an integer 30..3600")
                # events (phase 2a Task 4; mirrors Scenario::parse bad-event):
                # scripted case events, label/at_s only; with loop_s each must
                # fall inside one loop or it would never fire.
                evs = doc.get("events", [])
                if not isinstance(evs, list) or len(evs) > 64:
                    raise ValidationError(rel, "bad-event: events must be a list of at most 64")
                for ev in evs:
                    if not isinstance(ev, dict) or set(ev) != {"label", "at_s"}:
                        raise ValidationError(rel, "bad-event: entries take exactly label and at_s")
                    lb, at = ev["label"], ev["at_s"]
                    if not isinstance(lb, str) or not 1 <= len(lb) <= 24 or not all(0x20 <= ord(ch) < 0x7f for ch in lb):
                        raise ValidationError(rel, "bad-event: label must be 1..24 printable ASCII characters")
                    if not _is_num(at) or not math.isfinite(at) or at != int(at) or not 0 <= at <= 86400 * 30:
                        raise ValidationError(rel, "bad-event: at_s must be a non-negative integer")
                    if "loop_s" in doc and isinstance(doc["loop_s"], (int, float)) and at >= doc["loop_s"]:
                        raise ValidationError(rel, "bad-event: at_s must be below loop_s")
                # ramps/faults (Task 4): a typo'd id would silently never fire.
                for key, need in (("ramps", ("id", "to", "start_s", "dur_s")),
                                  ("faults", ("id", "quality", "start_s", "dur_s"))):
                    items = doc.get(key, [])
                    if not isinstance(items, list):
                        raise ValidationError(rel, f"scenario {key} must be a list")
                    for it in items:
                        if not isinstance(it, dict) or any(f not in it for f in need):
                            raise ValidationError(rel, f"scenario {key} entries need {list(need)}")
                        if catalog_ok and it["id"] not in known:
                            raise ValidationError(rel, f"scenario {key} references unknown signal {it['id']!r}")
                        if key == "ramps" and catalog_ok and known[it["id"]]["kind"] != "wave" and values(it["to"]) != arity(it["id"]):
                            raise ValidationError(rel, f"bad-scenario: ramp {it['id']!r} to has {values(it['to'])} value(s), catalog has {arity(it['id'])}")
                        if key == "faults" and it["quality"] not in ("ok", "stale", "disconnected", "lead_off"):
                            raise ValidationError(rel, f"scenario fault quality {it['quality']!r} is not ok|stale|disconnected|lead_off")
                # tables (phase 3, mirrors Scenario::parse bad-table):
                # {"labs": [["K", "4.1", "ok"], ...]} — 3-cell string rows,
                # flag ok|H|L|C, ids must name a catalog table signal.
                tabs = doc.get("tables", {})
                if not isinstance(tabs, dict):
                    raise ValidationError(rel, "bad-table: tables must be an object")
                for tid, rows in tabs.items():
                    if catalog_ok and (tid not in known or known[tid]["kind"] != "table"):
                        raise ValidationError(rel, f"bad-table: {tid!r} is not a table signal")
                    if not isinstance(rows, list):
                        raise ValidationError(rel, f"bad-table: {tid!r} must be a list of rows")
                    for row in rows:
                        if not (isinstance(row, list) and len(row) == 3
                                and all(isinstance(c, str) and 1 <= len(c) <= 24 for c in row)):
                            raise ValidationError(rel, f"bad-table: {tid!r} rows are 3 cells of 1..24 chars")
                        if row[2] not in ("ok", "H", "L", "C"):
                            raise ValidationError(rel, f"bad-table: {tid!r} flag must be ok|H|L|C")
                # frames (phase 4, mirrors Scenario::parse bad-frame):
                # {"us_frame": "us"} — ids must name a catalog frame signal.
                frames = doc.get("frames", {})
                if not isinstance(frames, dict):
                    raise ValidationError(rel, "bad-frame: frames must be an object")
                for fid, style in frames.items():
                    if catalog_ok and (fid not in known or known[fid]["kind"] != "frame"):
                        raise ValidationError(rel, f"bad-frame: {fid!r} is not a frame signal")
                    if style not in ("us", "photo", "endo_gi", "endo_uro", "endo_gastro", "endo_colon", "endo_cysto", "endo_turbt", "endo_turp"):
                        raise ValidationError(rel, f"bad-frame: style must be us|photo|endo_gi|endo_uro|endo_gastro|endo_colon|endo_cysto|endo_turbt|endo_turp, got {style!r}")
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)

    # presets/<name>.nxui + <name>.json
    pr_dir = os.path.join(root, "presets")
    if os.path.isdir(pr_dir):
        files = sorted(os.listdir(pr_dir))
        for fname in files:
            rel = f"medical/presets/{fname}"
            try:
                ext = fname.rsplit(".", 1)[1] if "." in fname else ""
                if ext not in ("nxui", "json"):
                    raise ValidationError(rel, "preset files must end in .nxui or .json")
                stem = fname[: -len(ext) - 1]
                ne = name_error(rel, stem)
                if ne:
                    raise ne
                with open(os.path.join(pr_dir, fname), "rb") as fh:
                    raw = fh.read()
                if ext == "nxui":
                    if len(raw) > med["preset_ui_max_bytes"]:
                        raise ValidationError(rel, f"too large ({len(raw)} > {med['preset_ui_max_bytes']} bytes)")
                    raw.decode("utf-8")
                    if not os.path.isfile(os.path.join(pr_dir, stem + ".json")):
                        raise ValidationError(rel, f"preset has no manifest {stem}.json")
                else:
                    if not os.path.isfile(os.path.join(pr_dir, stem + ".nxui")):
                        raise ValidationError(rel, f"manifest has no document {stem}.nxui")
                    doc = _med_json(rel, raw, med["preset_manifest_max_bytes"])
                    if not isinstance(doc, dict):
                        raise ValidationError(rel, "manifest must be an object")
                    for k in med["preset_manifest_required"]:
                        if k not in doc:
                            raise ValidationError(rel, f"manifest missing {k!r}")
                    if not isinstance(doc["summary"], str) or not doc["summary"].strip() or not isinstance(doc["family"], str) or not doc["family"].strip():
                        raise ValidationError(rel, "manifest summary and family must be non-empty strings")
                    for k in ("keywords", "required"):
                        if not (isinstance(doc[k], list) and all(isinstance(x, str) for x in doc[k])):
                            raise ValidationError(rel, f"manifest {k} must be a list of strings")
                    # demo_scenario (Task 10): `monitor <preset> demo` starts it,
                    # so a typo would fail only at the bedside demo.
                    if "demo_scenario" in doc:
                        ds = doc["demo_scenario"]
                        if not isinstance(ds, str) or not name_re.fullmatch(ds) or not os.path.isfile(os.path.join(sc_dir, ds + ".json")):
                            raise ValidationError(rel, f"demo_scenario {ds!r} does not name a scenario in medical/scenarios/")
                    # demo_beds (phase 2a Task 7): bed 1..N scenarios started by
                    # `monitor <preset> demo`; same typo rationale as above.
                    if "demo_beds" in doc:
                        db = doc["demo_beds"]
                        if not (isinstance(db, list) and 1 <= len(db) <= 8):
                            raise ValidationError(rel, "demo_beds must be a list of 1..8 scenario names")
                        for ds in db:
                            if not isinstance(ds, str) or not name_re.fullmatch(ds) or not os.path.isfile(os.path.join(sc_dir, ds + ".json")):
                                raise ValidationError(rel, f"demo_beds entry {ds!r} does not name a scenario in medical/scenarios/")
                    if catalog_ok:
                        for r in doc["required"]:
                            if r not in known:
                                raise ValidationError(rel, f"required signal {r!r} is not in the catalog")
                entries.append((rel, raw))
            except UnicodeDecodeError as e:
                errors.append(ValidationError(rel, f"invalid UTF-8: {e}"))
            except ValidationError as e:
                errors.append(e)

    # Anything else under medical/ is an unknown file, not silently shipped.
    for fname in sorted(os.listdir(root)):
        if fname not in ("signals.json", "scenarios", "presets", "edit_lexicon.json", "units.json", "settings_schema.json"):
            errors.append(ValidationError(f"medical/{fname}", "unknown file in medical/"))
    return entries


def collect_entries(source: str, schema: dict[str, Any]) -> list[tuple[str, bytes]]:
    """Walks the source tree, validates everything, and returns the sorted
    list of (archive_path, raw_bytes) entries. Raises ValidationError (via
    an aggregated list printed by the caller) on the first category of
    errors found — all errors across the tree are collected before raising
    so a single run reports everything wrong at once."""
    errors: list[ValidationError] = []
    entries: list[tuple[str, bytes]] = []

    # Agent world model (2026-12-02): tool preconditions/effects are checked
    # against the fact vocabulary, mirroring world_sim::tool_model.
    import world_model_check as wmc

    vocab = None
    facts = os.path.join(source, "world", "facts.json")
    if os.path.isfile(facts):
        try:
            with open(facts, encoding="utf-8") as fh:
                vocab = wmc.Vocab(fh.read())
        except (ValueError, KeyError, TypeError) as e:
            errors.append(ValidationError("world/facts.json", f"invalid vocabulary: {e}"))
        else:
            # Shipped in the seed: world_state.rs reads it from the embedded
            # archive (the kernel re-validates it, codes WF01..WF10).
            with open(facts, "rb") as fh:
                entries.append(("world/facts.json", fh.read()))
    # Learned layer v1 (plan Task 8): shipped prior + ask threshold, written
    # by tools/world_calibrate.py.  Optional; world_stats.rs re-validates
    # (codes WS01..WS03).
    th = os.path.join(source, "world", "thresholds.json")
    if os.path.isfile(th):
        with open(th, "rb") as fh:
            raw = fh.read()
        try:
            d = json.loads(raw)
            if d.get("version") != 1 or not isinstance(d.get("tools"), dict):
                raise ValueError("version/tools")
            entries.append(("world/thresholds.json", raw))
        except ValueError as e:
            errors.append(ValidationError("world/thresholds.json", f"invalid: {e}"))

    tools_dir = os.path.join(source, "tools")
    suffix = schema["tool"]["file_suffix"]
    # (rel, identifier, kind) for every name a planner or console caller
    # can address — mirrors agent_registry.rs's collision rule.
    idents: list[tuple[str, str, str]] = []
    if os.path.isdir(tools_dir):
        tool_files = sorted(f for f in os.listdir(tools_dir) if f.endswith(suffix))
        for fname in tool_files:
            rel = f"tools/{fname}"
            full = os.path.join(tools_dir, fname)
            try:
                with open(full, "rb") as fh:
                    raw = fh.read()
                # The device reads a manifest into a max_bytes buffer and
                # parse_tool caps the raw text, so the limit is on the FILE.
                if len(raw) > schema["tool"]["max_bytes"]:
                    raise ValidationError(rel, f"tool manifest too large ({len(raw)} > {schema['tool']['max_bytes']} bytes)")
                data = json.loads(raw.decode("utf-8"))
                info = validate_tool(rel, data, schema)
                try:
                    wmc.check_tool(vocab, data)
                except (wmc.WorldError, ValueError) as e:
                    raise ValidationError(rel, f"world model: {e}")
                # `agent tool add` addresses a tool by its file name; a
                # mismatch would let two files define one name.
                if info["name"] != fname[: -len(suffix)]:
                    raise ValidationError(rel, f"file name must be {info['name']}{suffix}")
                idents.append((rel, info["name"], "tool name"))
                for a in info["aliases"]:
                    idents.append((rel, a, "alias"))
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)
            except (json.JSONDecodeError, UnicodeDecodeError) as e:
                errors.append(ValidationError(rel, f"invalid JSON: {e}"))

        if len(tool_files) > schema["tool"]["max_count"]:
            errors.append(ValidationError("tools/", f"too many tools ({len(tool_files)} > {schema['tool']['max_count']})"))

    skills_dir = os.path.join(source, "skills")
    if os.path.isdir(skills_dir):
        for dir_name in sorted(os.listdir(skills_dir)):
            skill_dir = os.path.join(skills_dir, dir_name)
            skill_md = os.path.join(skill_dir, "SKILL.md")
            if not os.path.isfile(skill_md):
                continue
            rel = f"skills/{dir_name}/SKILL.md"
            try:
                with open(skill_md, "rb") as fh:
                    raw = fh.read()
                info = validate_skill(rel, dir_name, raw.decode("utf-8"), schema)
                idents.append((rel, info["name"], "skill name"))
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)
            except UnicodeDecodeError as e:
                errors.append(ValidationError(rel, f"invalid UTF-8: {e}"))

    # Name collisions across tools, aliases AND skills: every identifier a
    # planner could address must be unique across the whole catalog, or the
    # device registry refuses the load at boot ("name collision").
    # Compared with "-" and "_" folded together (2026-10-11), matching
    # agent_manifest::ident_eq_loose: the on-device planner fuzzy-accepts a
    # step head like `rag_lookup` as the skill `rag-lookup`, which is only
    # unambiguous while no two identifiers fold to the same text.
    seen: dict[str, tuple[str, str]] = {}
    for rel, ident, kind in idents:
        folded = ident.replace("-", "_")
        if folded in seen:
            other_rel, other_kind = seen[folded]
            errors.append(ValidationError(rel, f"{kind} {ident!r} collides with {other_kind} in {other_rel}"))
        else:
            seen[folded] = (rel, kind)

    prompts_dir = os.path.join(source, "prompts", "planner")
    # Every planner template must ship: prompts.rs falls back to the seed
    # copy when no operator override exists, and a missing one would leave
    # the device planner unavailable at plan time instead of failing here.
    for stem in TEMPLATE_KEY_BY_STEM:
        if not os.path.isfile(os.path.join(prompts_dir, f"{stem}.md")):
            errors.append(ValidationError(f"prompts/planner/{stem}.md", "missing planner template"))
    if os.path.isdir(prompts_dir):
        for fname in sorted(os.listdir(prompts_dir)):
            if not fname.endswith(".md"):
                continue
            stem = fname[: -len(".md")]
            rel = f"prompts/planner/{fname}"
            key = TEMPLATE_KEY_BY_STEM.get(stem)
            full = os.path.join(prompts_dir, fname)
            try:
                with open(full, "rb") as fh:
                    raw = fh.read()
                if key is None:
                    raise ValidationError(rel, f"unknown template file {fname!r}")
                validate_template(rel, key, raw.decode("utf-8"), schema)
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)
            except UnicodeDecodeError as e:
                errors.append(ValidationError(rel, f"invalid UTF-8: {e}"))

    # ── synthesis system instructions ──
    # prompts.rs falls back to these seed copies when no operator override
    # exists; a missing one would leave local script synthesis with an EMPTY
    # system instruction instead of failing here.  UTF-8 (not pure ASCII) on
    # purpose: the GUI arm's prose uses em-dashes; only the generated script
    # must be ASCII.
    synth_schema = schema["synthesis"]
    synth_dir = os.path.join(source, "prompts", "synthesis")
    for fname in synth_schema["files"]:
        if not os.path.isfile(os.path.join(synth_dir, fname)):
            errors.append(ValidationError(f"prompts/synthesis/{fname}", "missing synthesis prompt"))
    if os.path.isdir(synth_dir):
        for fname in sorted(os.listdir(synth_dir)):
            rel = f"prompts/synthesis/{fname}"
            full = os.path.join(synth_dir, fname)
            if fname not in synth_schema["files"]:
                errors.append(ValidationError(rel, f"unknown synthesis prompt file {fname!r}"))
                continue
            try:
                with open(full, "rb") as fh:
                    raw = fh.read()
                if not raw.decode("utf-8").strip():
                    raise ValidationError(rel, "empty synthesis prompt")
                if len(raw) > synth_schema["max_bytes"]:
                    raise ValidationError(rel, f"synthesis prompt too large ({len(raw)} > {synth_schema['max_bytes']} bytes)")
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)
            except UnicodeDecodeError as e:
                errors.append(ValidationError(rel, f"invalid UTF-8: {e}"))

    # ── editor Ask-AI prompts (`edit` / `nano` ^T) ──
    # Same contract as the synthesis block: prompts.rs falls back to these
    # seed copies (`editor.*`), so a missing or empty one fails the build
    # instead of sending the model an empty instruction from the editor.
    editor_schema = schema["editor"]
    editor_dir = os.path.join(source, "prompts", "editor")
    for fname in editor_schema["files"]:
        if not os.path.isfile(os.path.join(editor_dir, fname)):
            errors.append(ValidationError(f"prompts/editor/{fname}", "missing editor prompt"))
    if os.path.isdir(editor_dir):
        for fname in sorted(os.listdir(editor_dir)):
            rel = f"prompts/editor/{fname}"
            full = os.path.join(editor_dir, fname)
            if fname not in editor_schema["files"]:
                errors.append(ValidationError(rel, f"unknown editor prompt file {fname!r}"))
                continue
            try:
                with open(full, "rb") as fh:
                    raw = fh.read()
                if not raw.decode("utf-8").strip():
                    raise ValidationError(rel, "empty editor prompt")
                if len(raw) > editor_schema["max_bytes"]:
                    raise ValidationError(rel, f"editor prompt too large ({len(raw)} > {editor_schema['max_bytes']} bytes)")
                entries.append((rel, raw))
            except ValidationError as e:
                errors.append(e)
            except UnicodeDecodeError as e:
                errors.append(ValidationError(rel, f"invalid UTF-8: {e}"))

    entries.extend(_validate_medical(source, schema, errors))

    router_path = os.path.join(source, "router.json")
    if os.path.isfile(router_path):
        rel = "router.json"
        try:
            with open(router_path, "rb") as fh:
                raw = fh.read()
            # Mirrors parse_router_config's TooLarge: the device reads
            # router.json into a buffer of exactly max_bytes.
            if len(raw) > schema["router"]["max_bytes"]:
                raise ValidationError(rel, f"router.json too large ({len(raw)} > {schema['router']['max_bytes']} bytes)")
            data = json.loads(raw.decode("utf-8"))
            validate_router(rel, data, schema)
            entries.append((rel, raw))
        except ValidationError as e:
            errors.append(e)
        except (json.JSONDecodeError, UnicodeDecodeError) as e:
            errors.append(ValidationError(rel, f"invalid JSON: {e}"))
    else:
        errors.append(ValidationError("router.json", "missing"))

    if errors:
        for e in errors:
            print(str(e), file=sys.stderr)
        sys.exit(2)

    entries.sort(key=lambda e: e[0])
    return entries


def pack(entries: list[tuple[str, bytes]]) -> bytes:
    """Serializes the NXAS1 archive: magic, u32le count, [u16le path_len,
    path, u32le len, bytes] per entry (sorted paths — no filesystem mtimes
    enter the format, so the archive is byte-for-byte reproducible), then a
    32-byte SHA-256 trailer over everything before it."""
    body = bytearray()
    body += MAGIC
    body += struct.pack("<I", len(entries))
    for path, data in entries:
        path_bytes = path.encode("utf-8")
        body += struct.pack("<H", len(path_bytes))
        body += path_bytes
        body += struct.pack("<I", len(data))
        body += data
    trailer = hashlib.sha256(bytes(body)).digest()
    return bytes(body) + trailer


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--source", required=True, help="path to the .agents/nexusai data tree")
    ap.add_argument("--output", help="path to write the NXAS1 archive")
    ap.add_argument("--check", action="store_true", help="validate only, do not write an archive")
    args = ap.parse_args()

    if not args.check and not args.output:
        print("error: --output is required unless --check is given", file=sys.stderr)
        return 2

    schema = load_schema()
    entries = collect_entries(args.source, schema)

    if args.check:
        print(f"agentic bundle: {len(entries)} entries OK")
        return 0

    archive = pack(entries)
    with open(args.output, "wb") as f:
        f.write(archive)
    digest = hashlib.sha256(archive).hexdigest()
    print(f"agentic bundle: {len(entries)} entries, {len(archive)} bytes, sha256={digest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
