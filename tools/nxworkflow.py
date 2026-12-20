#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Host-side reader, validator and converter for NexusAI workflow files
(`nxworkflow/1`).

A workflow is one JSON or YAML file a developer writes on their own machine
and deploys with `nxdev workflow push`.  The device reads JSON only; this
module converts YAML and applies the SAME rules as the kernel parser
`src/kernel/workflow_file.rs`, so a file that passes here installs there.
The two are held together by `tests/fixtures/workflow/` (Rust host test
`workflow_fixtures_*`, Python `tests/python/test_nxworkflow.py`): change a
rule in both places and regenerate the fixtures.

Spec: docs/superpowers/specs/2026-12-06-workflow-file-design.md.
Standard library only; PyYAML is used when installed and needed.
"""
from __future__ import annotations

import json
import pathlib
import re
import sys

FORMAT = "nxworkflow/1"
MAX_BYTES = 65536
ROOT_KEYS = ("format", "name", "version", "publisher", "description", "examples",
             "tags", "tier", "inject", "inputs", "guidance", "steps")
STEP_KEYS = ("id", "cmd", "needs")
MAX_STEPS, MAX_NEEDS, MAX_ID, MAX_CMD = 64, 16, 32, 256
MAX_INPUTS, MAX_INPUT_NAME = 8, 32
MAX_DESCRIPTION, MAX_LIST_ITEMS, MAX_EXAMPLE, MAX_GUIDANCE = 256, 16, 160, 4096

_NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,23}\Z")
_IDENT = re.compile(r"[A-Za-z0-9_-]+\Z")
_TAG = re.compile(r"[a-z0-9_-]{1,32}\Z")
_VERSION = re.compile(r"[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\Z")

REASONS = {
    "WF01": "not valid JSON or YAML",
    "WF02": "file larger than 64 KiB",
    "WF03": f'format must be "{FORMAT}"',
    "WF04": "missing or wrong type",
    "WF05": "unknown or repeated key",
    "WF06": "bad name (a-z 0-9 _ -, at most 24 characters, equal to the file name)",
    "WF07": "version must be MAJOR.MINOR.PATCH in digits",
    "WF08": "bad publisher (a-z 0-9 _ -, at most 24 characters)",
    "WF09": "steps",
    "WF10": "inputs",
    "WF11": "text cannot be stored unchanged",
    "WF12": "not allowed",
}


class WorkflowError(Exception):
    """A refusal with the kernel's stable code (`WF01`..`WF12`)."""

    def __init__(self, code: str, detail: str = ""):
        if code == "WF05":
            detail = _shown_key(detail)
        self.code = code
        self.detail = detail
        text = REASONS[code]
        super().__init__(f"{text}: {detail}" if detail else text)


def _shown_key(key: str) -> str:
    """A file's key as it may be printed (kernel `shown_key`): the file is a
    third party's, so no newline, escape or long text reaches the terminal."""
    raw = key.encode("utf-8", "replace")
    shown = "".join(chr(b) if chr(b).isascii() and (chr(b).isalnum() or chr(b) in "_-") else "?"
                    for b in raw[:32])
    return shown + ("..." if len(raw) > 32 else "")


def stem_of(path: pathlib.Path) -> str:
    """`ward-check.workflow.yaml` -> `ward-check` (also plain `.json`/`.yaml`)."""
    name = path.name
    for suffix in (".workflow.json", ".workflow.yaml", ".workflow.yml",
                   ".json", ".yaml", ".yml"):
        if name.endswith(suffix):
            return name[: -len(suffix)]
    return name


class _Object(dict):
    """A parsed object that remembers a repeated key.  The repeat is reported
    where the kernel reports it (after `format`, and as WF10 inside
    `inputs`), not at load time, so both sides give one code for one file."""
    repeated = None


def _no_duplicates(pairs):
    out = _Object()
    for key, value in pairs:
        try:
            if key in out and out.repeated is None:
                out.repeated = str(key)
            out[key] = value
        except TypeError:  # YAML complex key (a list or map used as a key)
            raise WorkflowError("WF01", "a key must be plain text") from None
    return out


def _encodable(value) -> bool:
    """False for text UTF-8 cannot carry (a lone surrogate from a JSON
    escape): the kernel's JSON reader refuses it, and so must the host."""
    if isinstance(value, str):
        try:
            value.encode("utf-8")
        except UnicodeEncodeError:
            return False
        return True
    if isinstance(value, dict):
        return all(_encodable(k) and _encodable(v) for k, v in value.items())
    if isinstance(value, list):
        return all(_encodable(v) for v in value)
    return True


def _load_yaml(text: str):
    try:
        import yaml
    except ImportError:
        raise WorkflowError(
            "WF01", "PyYAML is not installed: pip install pyyaml, or write the file as JSON"
        ) from None

    class Loader(yaml.SafeLoader):
        pass

    def mapping(loader, node, deep=False):
        pairs = [(loader.construct_object(k, deep=deep), loader.construct_object(v, deep=deep))
                 for k, v in node.value]
        return _no_duplicates(pairs)

    Loader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, mapping)
    try:
        return yaml.load(text, Loader=Loader)  # noqa: S506 - SafeLoader subclass
    except yaml.YAMLError as err:
        raise WorkflowError("WF01", str(err).splitlines()[0]) from None
    except (TypeError, RecursionError):
        raise WorkflowError("WF01", "a key must be plain text") from None


def load(path: pathlib.Path):
    """Read a workflow file (JSON, or YAML by suffix) into plain Python data."""
    raw = pathlib.Path(path).read_bytes()
    if len(raw) > MAX_BYTES:
        raise WorkflowError("WF02")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise WorkflowError("WF01", "not UTF-8") from None
    if str(path).endswith((".yaml", ".yml")):
        doc = _load_yaml(text)
    else:
        try:
            doc = json.loads(text, object_pairs_hook=_no_duplicates)
        except json.JSONDecodeError as err:
            raise WorkflowError("WF01", err.msg) from None
        except RecursionError:
            raise WorkflowError("WF01", "nested too deeply") from None
    if not _encodable(doc):
        raise WorkflowError("WF01", "text that is not valid Unicode")
    return doc


def _check_keys(obj: dict, allowed) -> None:
    for key in obj:
        if key not in allowed:
            raise WorkflowError("WF05", str(key))
    if getattr(obj, "repeated", None) is not None:
        raise WorkflowError("WF05", obj.repeated)


def _req_str(obj: dict, key: str) -> str:
    value = obj.get(key)
    if not isinstance(value, str):
        raise WorkflowError("WF04", key)
    return value


def _opt_str(obj: dict, key: str):
    if key not in obj:
        return None
    return _req_str(obj, key)


def _opt_str_list(obj: dict, key: str) -> list:
    if key not in obj:
        return []
    value = obj[key]
    if not isinstance(value, list) or not all(isinstance(x, str) for x in value):
        raise WorkflowError("WF04", key)
    return value


def _display_unsafe(c: str) -> bool:
    """`workflow_file::display_unsafe`: C0/C1 controls and the Unicode
    bidi/format controls that reorder or hide text on screen."""
    o = ord(c)
    return (o <= 0x1F or 0x7F <= o <= 0x9F or o == 0x061C or 0x200B <= o <= 0x200F
            or 0x2028 <= o <= 0x202E or 0x2060 <= o <= 0x2069 or o == 0xFEFF)


def _has_control(text: str, allow_newline: bool = False) -> bool:
    return any(_display_unsafe(c) and not (allow_newline and c == "\n") for c in text)


def _nbytes(text: str) -> int:
    return len(text.encode("utf-8"))


# The kernel trims with Rust `str::trim` (Unicode White_Space); Python's
# `str.strip()` uses a slightly different set, so compare the edge characters
# against the Rust set explicitly.
_RUST_WS = set("\t\n\x0b\x0c\r \x85\xa0     　") | {
    chr(c) for c in range(0x2000, 0x200B)}


def _trimmed(text: str) -> bool:
    return not text or (text[0] not in _RUST_WS and text[-1] not in _RUST_WS)


def _single_line_ok(text: str, max_bytes: int) -> bool:
    quoted = len(text) >= 2 and text[0] == text[-1] and text[0] in "\"'"
    return (bool(text) and _nbytes(text) <= max_bytes and _trimmed(text)
            and not _has_control(text) and not quoted and text[0] not in "[{")


def _valid_cmd(cmd: str) -> bool:
    words = cmd.split()
    return (bool(cmd) and len(cmd) <= MAX_CMD and cmd.strip(" ") == cmd
            and all(0x20 <= ord(c) <= 0x7E and c not in '"\\' for c in cmd)
            and bool(words) and words[0] not in ("skill", "dag")
            and "```" not in cmd)


def _placeholders(cmd: str) -> list:
    out, pos = [], 0
    while True:
        start = cmd.find("${", pos)
        if start < 0:
            return out
        if start > 0 and cmd[start - 1] == "$":
            raise WorkflowError("WF10", '"$${" is not supported')
        end = cmd.find("}", start + 2)
        if end < 0:
            raise WorkflowError("WF10", "unterminated ${")
        out.append(cmd[start + 2:end])
        pos = end + 1


def validate(doc, stem: str | None = None, tools: set | None = None) -> None:
    """Raise `WorkflowError` unless `doc` is a valid nxworkflow/1 document.

    `stem`: when given, `name` must equal it (the developer's file name).
    `tools`: when given, every step's tool must be in it (the device's or the
    repository seed's tool names).  The kernel makes that check at install.
    """
    if not isinstance(doc, dict):
        raise WorkflowError("WF04", "object")
    if doc.get("format") != FORMAT:
        raise WorkflowError("WF03")
    _check_keys(doc, ROOT_KEYS)

    name = _req_str(doc, "name")
    if not _NAME.match(name):
        raise WorkflowError("WF06", name)
    if not _VERSION.match(_req_str(doc, "version")):
        raise WorkflowError("WF07")
    if not _NAME.match(_req_str(doc, "publisher")):
        raise WorkflowError("WF08")
    if not _single_line_ok(_req_str(doc, "description"), MAX_DESCRIPTION):
        raise WorkflowError("WF11", "description")
    examples = _opt_str_list(doc, "examples")
    if len(examples) > MAX_LIST_ITEMS or not all(
            _single_line_ok(e, MAX_EXAMPLE) for e in examples):
        raise WorkflowError("WF11", "examples")
    tags = _opt_str_list(doc, "tags")
    if len(tags) > MAX_LIST_ITEMS or not all(_TAG.match(t) for t in tags):
        raise WorkflowError("WF11", "tags")
    tier = _opt_str(doc, "tier")
    if tier is not None and tier not in ("advisory", "staged", "full"):
        raise WorkflowError("WF12", "tier")
    inject = _opt_str(doc, "inject")
    if inject is not None and inject not in ("on-match", "never"):
        raise WorkflowError("WF12", "inject")
    guidance = _opt_str(doc, "guidance") or ""
    if (_nbytes(guidance) > MAX_GUIDANCE or not _trimmed(guidance) or "```" in guidance
            or _has_control(guidance, allow_newline=True)):
        raise WorkflowError("WF11", "guidance")

    inputs = []
    if "inputs" in doc:
        raw = doc["inputs"]
        if not isinstance(raw, dict):
            raise WorkflowError("WF04", "inputs")
        if len(raw) > MAX_INPUTS:
            raise WorkflowError("WF10", "more than 8 inputs")
        if getattr(raw, "repeated", None) is not None:
            raise WorkflowError("WF10", "repeated input")
        for key, spec in raw.items():
            if not isinstance(key, str) or not _IDENT.match(key) or len(key) > MAX_INPUT_NAME:
                raise WorkflowError("WF10", "bad input name")
            if spec != {"type": "string"}:
                raise WorkflowError("WF10", 'input must be {"type":"string"}')
            inputs.append(key)

    steps = doc.get("steps")
    if not isinstance(steps, list):
        raise WorkflowError("WF04", "steps")
    if not steps:
        raise WorkflowError("WF09", "at least one step is required")
    if len(steps) > MAX_STEPS:
        raise WorkflowError("WF09", "more than 64 steps")
    seen, used = [], []
    for step in steps:
        if not isinstance(step, dict):
            raise WorkflowError("WF04", "step")
        _check_keys(step, STEP_KEYS)
        step_id, cmd = _req_str(step, "id"), _req_str(step, "cmd")
        needs = _opt_str_list(step, "needs")
        if not _IDENT.match(step_id) or len(step_id) > MAX_ID:
            raise WorkflowError("WF09", "bad step id")
        if step_id in seen:
            raise WorkflowError("WF09", "duplicate step id")
        if not _valid_cmd(cmd):
            raise WorkflowError("WF09", "bad cmd")
        if len(needs) > MAX_NEEDS:
            raise WorkflowError("WF09", "more than 16 needs")
        for index, need in enumerate(needs):
            if need not in seen:
                raise WorkflowError("WF09", "needs must name an earlier step")
            if need in needs[:index]:
                raise WorkflowError("WF09", "repeated needs entry")
        seen.append(step_id)
    for step in steps:  # after every step's own checks, as the kernel does
        used.extend(_placeholders(step["cmd"]))
    if any(u not in inputs for u in used):
        raise WorkflowError("WF10", "${...} names an undeclared input")
    if any(i not in used for i in inputs):
        raise WorkflowError("WF10", "input is not used by any step")

    if _nbytes(skill_markdown(doc)) > MAX_BYTES:
        raise WorkflowError("WF02")

    # Host-only checks (the kernel takes the name from the file itself and
    # checks tools against its live registry at install time).
    if stem is not None and name != stem:
        raise WorkflowError("WF06", f"name {name!r} does not match the file name {stem!r}")
    if tools is not None:
        for step in steps:
            tool = step["cmd"].split()[0]
            if tool not in tools:
                raise WorkflowError("WF09", f"unknown tool {tool}")


def skill_markdown(doc: dict) -> str:
    """The SKILL.md the device stores for a VALID document (kernel
    `WorkflowFile::to_skill_markdown`, byte for byte): its size is the second
    half of the 64 KiB rule."""
    steps = []
    for step in doc["steps"]:
        item = f'{{"id":"{step["id"]}","cmd":"{step["cmd"]}"'
        if step.get("needs"):
            item += ',"needs":[' + ",".join(f'"{n}"' for n in step["needs"]) + "]"
        steps.append(item + "}")
    guidance = doc.get("guidance") or ""
    body = (guidance + "\n\n" if guidance else "") + (
        '```json\n{"name":"' + doc["name"] + '","steps":[' + ",".join(steps) + "]}\n```\n")
    out = ["---", f'name: {doc["name"]}', f'description: {doc["description"]}',
           f'version: {doc["version"]}', f'publisher: {doc["publisher"]}', "origin: workflow"]
    if doc.get("examples"):
        out.append("examples:")
        out.extend(f"  - {e}" for e in doc["examples"])
    if doc.get("tags"):
        out.append("tags: [" + ", ".join(doc["tags"]) + "]")
    out.append("inject: never" if doc.get("inject") == "never" else "inject: on-match")
    out.append(f'tier: {doc.get("tier", "staged")}')
    if doc.get("inputs"):
        out.append("params:")
        out.extend(f"  {i}: {{ type: string, required: true }}" for i in doc["inputs"])
    out.append(f"cost_tokens: {_nbytes(body) // 4}")
    out.append("---")
    return "\n".join(out) + "\n" + body


def canonical_json(doc: dict) -> bytes:
    """The bytes pushed to the device: keys in documented order, compact."""
    ordered = {key: doc[key] for key in ROOT_KEYS if key in doc}
    ordered["steps"] = [{key: step[key] for key in STEP_KEYS if key in step}
                        for step in doc["steps"]]
    return (json.dumps(ordered, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")


def seed_tools(repo: pathlib.Path) -> set:
    """Tool names of the in-repo seed (offline stand-in for a device's list)."""
    return {p.stem for p in (pathlib.Path(repo) / ".agents" / "nexusai" / "tools").glob("*.json")}


def starter(name: str, yaml_form: bool) -> str:
    """A small valid workflow a developer edits."""
    if not _NAME.match(name):
        raise WorkflowError("WF06", name)
    if yaml_form:
        return (
            "# NexusAI workflow file. Check it:  nxdev workflow check <this file>\n"
            f"format: {FORMAT}\n"
            f"name: {name}            # must equal the file name\n"
            "version: 0.1.0\n"
            "publisher: my-org        # a label; shown as unverified on the device\n"
            "description: Show the OS status, then storage\n"
            "examples:\n"
            f"  - run {name}\n"
            "tier: advisory\n"
            "steps:                   # each cmd is a tool already on the device\n"
            "  - id: os\n"
            "    cmd: status\n"
            "  - id: storage\n"
            "    cmd: storage_status\n"
            "    needs: [os]\n"
        )
    doc = {
        "format": FORMAT, "name": name, "version": "0.1.0", "publisher": "my-org",
        "description": "Show the OS status, then storage",
        "examples": [f"run {name}"], "tier": "advisory",
        "steps": [{"id": "os", "cmd": "status"},
                  {"id": "storage", "cmd": "storage_status", "needs": ["os"]}],
    }
    return json.dumps(doc, indent=2) + "\n"


def json_schema() -> dict:
    """JSON Schema for editors (completion, inline errors).  Generated from
    the constants above; `tools/vscode-nexusai/schemas/workflow.schema.json`
    is this output, drift-checked by tests/python/test_nxworkflow.py.  The
    schema is a convenience: `validate` is the authority."""
    name = {"type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,23}$"}
    ident = "^[A-Za-z0-9_-]{1,32}$"
    return {
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "NexusAI workflow file (nxworkflow/1)",
        "type": "object",
        "additionalProperties": False,
        "required": ["format", "name", "version", "publisher", "description", "steps"],
        "properties": {
            "format": {"const": FORMAT},
            "name": {**name, "description": "Must equal the file name."},
            "version": {"type": "string", "pattern": "^[0-9]{1,5}\\.[0-9]{1,5}\\.[0-9]{1,5}$"},
            "publisher": {**name, "description": "A label; unverified on the device."},
            "description": {"type": "string", "minLength": 1, "maxLength": MAX_DESCRIPTION,
                            "description": f"At most {MAX_DESCRIPTION} bytes of UTF-8 "
                                           "(the editor counts characters)."},
            "examples": {"type": "array", "maxItems": MAX_LIST_ITEMS,
                         "items": {"type": "string", "minLength": 1, "maxLength": MAX_EXAMPLE}},
            "tags": {"type": "array", "maxItems": MAX_LIST_ITEMS,
                     "items": {"type": "string", "pattern": "^[a-z0-9_-]{1,32}$"}},
            "tier": {"enum": ["advisory", "staged", "full"]},
            "inject": {"enum": ["on-match", "never"]},
            "guidance": {"type": "string", "maxLength": MAX_GUIDANCE,
                         "description": f"At most {MAX_GUIDANCE} bytes of UTF-8 "
                                        "(the editor counts characters)."},
            "inputs": {
                "type": "object", "maxProperties": MAX_INPUTS,
                "propertyNames": {"pattern": ident},
                "additionalProperties": {
                    "type": "object", "additionalProperties": False, "required": ["type"],
                    "properties": {"type": {"const": "string"}}},
            },
            "steps": {
                "type": "array", "minItems": 1, "maxItems": MAX_STEPS,
                "items": {
                    "type": "object", "additionalProperties": False,
                    "required": ["id", "cmd"],
                    "properties": {
                        "id": {"type": "string", "pattern": ident},
                        "cmd": {"type": "string", "minLength": 1, "maxLength": MAX_CMD,
                                "description": "A tool already on the device, "
                                               "optionally followed by its argument."},
                        "needs": {"type": "array", "maxItems": MAX_NEEDS,
                                  "items": {"type": "string", "pattern": ident}},
                    },
                },
            },
        },
    }


def main(argv: list) -> int:
    if argv == ["--emit-schema"]:
        sys.stdout.write(json.dumps(json_schema(), indent=2) + "\n")
        return 0
    sys.stderr.write("usage: nxworkflow.py --emit-schema   (use nxdev workflow ... otherwise)\n")
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
