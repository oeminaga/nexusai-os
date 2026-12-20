#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Host-side reader, validator and converter for NexusAI agent packages
(`nxpackage/1`).

A package is one JSON or YAML file that carries everything an agentic
solution needs: tools, skills, workflows, prompts, policies and configured
agents.  The device reads JSON only; this module converts YAML and applies
the SAME rules as the kernel parser `src/kernel/package_file.rs`, held
together by `tests/fixtures/package/` (Rust host test `package_fixtures_*`,
Python `tests/python/test_nxpackage.py`): change a rule in both places and
regenerate the fixtures.

Guide: docs/development/packages.md.  Spec:
docs/superpowers/specs/2026-12-06-agent-package-design.md.
Standard library only; PyYAML is used when installed and needed.
"""
from __future__ import annotations

import json
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import nxworkflow  # noqa: E402

FORMAT = "nxpackage/1"
MAX_BYTES = 65536
MAX_ITEMS, MAX_LIST = 16, 64
MAX_PROMPT, MAX_DESCRIPTION, MAX_TOOL_BYTES = 1024, 256, 2048
MODEL_ROLES = ("primary", "planner", "coder")
MAX_PLAYS, MAX_WHEN, MAX_MATCH, MAX_MATCH_PHRASE = 8, 120, 8, 48
MAX_AGENT_PLAYBOOKS, MAX_AGENT_PLAYS = 4, 16
ROOT_KEYS = ("format", "name", "version", "publisher", "description", "policy",
             "tools", "skills", "workflows", "prompts", "policies", "agents", "playbooks",
             "channels")
TOOL_KEYS = ("name", "description", "parameters", "cli_template", "tier", "plan_step",
             "examples", "tags", "aliases", "egress")
PROMPT_KEYS = ("name", "text")
POLICY_KEYS = ("name", "allow_tools", "max_tier", "egress", "require_approval")
AGENT_KEYS = ("name", "description", "prompt", "policy", "tools", "skills", "workflows",
              "model", "max_steps", "temperature", "playbook", "playbooks")
PLAY_KEYS = ("when", "match", "do")
PLAYBOOK_KEYS = ("name", "description", "plays")
CHANNEL_KEYS = ("name", "description", "send", "receive")
DEFAULT_AGENT = "default"
PLAY_OUTSIDE = "play do must be one of the agent's tools, skills or workflows"
TIERS = ("advisory", "staged", "full")
TEMPLATE_FORBIDDEN = ";|&$`\n\r"

_NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,23}\Z")
_ALIAS = re.compile(r"[a-z0-9][a-z0-9_-]{0,31}\Z")
_VERSION = re.compile(r"[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\Z")

REASONS = {
    "PK01": "not valid JSON or YAML",
    "PK02": "file larger than 64 KiB",
    "PK03": f'format must be "{FORMAT}"',
    "PK04": "missing or wrong type",
    "PK05": "unknown or repeated key",
    "PK06": "bad name (a-z 0-9 _ -, at most 24 characters, equal to the file name)",
    "PK07": "version must be MAJOR.MINOR.PATCH in digits",
    "PK08": "bad publisher (a-z 0-9 _ -, at most 24 characters)",
    "PK09": "tool",
    "PK10": "skill or workflow",
    "PK11": "prompt",
    "PK12": "policy",
    "PK13": "agent",
    "PK14": "name used twice or not found",
    "PK15": "text cannot be stored unchanged",
}


class PackageError(Exception):
    """A refusal with the kernel's stable code (`PK01`..`PK15`)."""

    def __init__(self, code: str, detail: str = ""):
        if code == "PK05":
            detail = nxworkflow._shown_key(detail)
        self.code = code
        self.detail = detail
        text = REASONS[code]
        super().__init__(f"{text}: {detail}" if detail else text)


def stem_of(path: pathlib.Path) -> str:
    name = pathlib.Path(path).name
    for suffix in (".nxpackage.json", ".nxpackage.yaml", ".nxpackage.yml",
                   ".json", ".yaml", ".yml"):
        if name.endswith(suffix):
            return name[: -len(suffix)]
    return name


def load(path: pathlib.Path):
    """Read a package manifest (JSON, or YAML by suffix) into Python data."""
    try:
        return nxworkflow.load(path)
    except nxworkflow.WorkflowError as error:
        code = {"WF01": "PK01", "WF02": "PK02"}.get(error.code, "PK01")
        raise PackageError(code, error.detail) from None


def _check_keys(obj: dict, allowed) -> None:
    for key in obj:
        if key not in allowed:
            raise PackageError("PK05", str(key))
    if getattr(obj, "repeated", None) is not None:
        raise PackageError("PK05", obj.repeated)


def _req_str(obj: dict, key: str) -> str:
    value = obj.get(key)
    if not isinstance(value, str):
        raise PackageError("PK04", key)
    return value


def _opt_str(obj: dict, key: str):
    return _req_str(obj, key) if key in obj else None


def _section(doc: dict, key: str) -> list:
    if key not in doc:
        return []
    value = doc[key]
    if not isinstance(value, list):
        raise PackageError("PK04", key)
    if len(value) > MAX_ITEMS:
        raise PackageError("PK04", "more than 16 entries in a section")
    return value


def _name_list(obj: dict, key: str, code: str) -> list:
    if key not in obj:
        return []
    value = obj[key]
    if not isinstance(value, list) or not all(isinstance(x, str) for x in value):
        raise PackageError("PK04", key)
    if len(value) > MAX_LIST:
        raise PackageError(code, "list longer than 64")
    for index, name in enumerate(value):
        if not _NAME.match(name) or name in value[:index]:
            raise PackageError(code, key)
    return value


def _line_ok(text, max_bytes: int) -> bool:
    return (isinstance(text, str) and bool(text) and nxworkflow._nbytes(text) <= max_bytes
            and nxworkflow._trimmed(text) and not nxworkflow._has_control(text))


def _entry_name(entry) -> str:
    name = entry.get("name") if isinstance(entry, dict) else None
    return name if isinstance(name, str) and _NAME.match(name) else "?"


def _is_whole(value, low: int, high: int) -> bool:
    return (isinstance(value, (int, float)) and not isinstance(value, bool)
            and value == int(value) and low <= value <= high)


def _check_tool(tool) -> None:
    """The kernel's `parse_tool` for the keys a package may use."""
    if not isinstance(tool, dict):
        raise PackageError("PK04", "tool")
    _check_keys(tool, TOOL_KEYS)
    name = _entry_name(tool)
    str_list = lambda v: isinstance(v, list) and all(isinstance(x, str) for x in v)  # noqa: E731
    examples, tags = tool.get("examples", []), tool.get("tags", [])
    if not (_line_ok(tool.get("description"), MAX_DESCRIPTION)
            and str_list(examples) and len(examples) <= MAX_ITEMS
            and all(_line_ok(e, 160) for e in examples)
            and str_list(tags) and len(tags) <= MAX_ITEMS
            and all(_NAME.match(t) for t in tags)):
        raise PackageError("PK15", name)
    template, params = tool.get("cli_template"), tool.get("parameters", {})
    aliases = tool.get("aliases", [])
    ok = (
        len(json.dumps(tool, ensure_ascii=False, separators=(",", ":")).encode()) <= MAX_TOOL_BYTES
        and name != "?"
        and tool.get("tier") in TIERS
        and isinstance(template, str)
        and all(0x20 <= ord(c) <= 0x7E and c not in TEMPLATE_FORBIDDEN for c in template)
        and isinstance(params, dict)
        and all(isinstance(k, str) and _NAME.match(k) and isinstance(v, dict)
                and isinstance(v.get("type"), str)
                and isinstance(v.get("required", False), bool)
                for k, v in params.items())
        and ("{arg}" in template) == bool(params)
        and template.count("{arg}") <= 1
        and all(isinstance(tool.get(k, False), bool) for k in ("plan_step", "egress"))
        and str_list(aliases) and all(_ALIAS.match(a) for a in aliases)
    )
    if not ok:
        raise PackageError("PK09", name)


def _skill_doc(entry, doc: dict, workflow: bool) -> dict:
    """An entry completed into a workflow file, as the kernel does."""
    if not isinstance(entry, dict):
        raise PackageError("PK04", "skill")
    full = nxworkflow._Object()
    full.update({"format": nxworkflow.FORMAT, "version": doc["version"],
                 "publisher": doc["publisher"]})
    for key, value in entry.items():
        if key in ("format", "version", "publisher") and full.repeated is None:
            full.repeated = key
        full[key] = value
    if getattr(entry, "repeated", None) is not None and full.repeated is None:
        full.repeated = entry.repeated
    if workflow and "inject" not in entry:
        full["inject"] = "never"
    try:
        nxworkflow.validate(full)
    except nxworkflow.WorkflowError as error:
        raise PackageError("PK10", f"{_entry_name(entry)} {error.code} {error}") from None
    return full


def _check_policy(policy) -> None:
    if not isinstance(policy, dict):
        raise PackageError("PK04", "policy")
    _check_keys(policy, POLICY_KEYS)
    if not _NAME.match(_req_str(policy, "name")):
        raise PackageError("PK12", "name")
    if "allow_tools" not in policy:
        raise PackageError("PK12", "allow_tools is required")
    tier = _opt_str(policy, "max_tier")
    if tier is not None and tier not in TIERS:
        raise PackageError("PK12", "max_tier")
    egress = _opt_str(policy, "egress")
    if egress is not None and egress not in ("allow", "deny"):
        raise PackageError("PK12", "egress")
    allow = _name_list(policy, "allow_tools", "PK12")
    approval = _name_list(policy, "require_approval", "PK12")
    if any(t not in allow for t in approval):
        raise PackageError("PK12", "require_approval names a tool that is not in allow_tools")


def _check_agent(agent) -> None:
    if not isinstance(agent, dict):
        raise PackageError("PK04", "agent")
    _check_keys(agent, AGENT_KEYS)
    name = _req_str(agent, "name")
    if not _NAME.match(name) or name == "default":
        raise PackageError("PK13", "name")
    if not _line_ok(_req_str(agent, "description"), MAX_DESCRIPTION):
        raise PackageError("PK15", "agent description")
    model = _opt_str(agent, "model")
    if model is not None and model not in MODEL_ROLES:
        raise PackageError("PK13", "model must be primary, planner or coder")
    if "max_steps" in agent and not _is_whole(agent["max_steps"], 1, 64):
        raise PackageError("PK13", "max_steps must be 1 to 64")
    if "temperature" in agent and not _is_whole(agent["temperature"], 0, 0):
        raise PackageError("PK13", "temperature must be 0")
    skills = _name_list(agent, "skills", "PK13")
    if any(w in skills for w in _name_list(agent, "workflows", "PK13")):
        raise PackageError("PK13", "workflows")
    for key in ("prompt", "policy"):
        value = _opt_str(agent, key)
        if value is not None and not _NAME.match(value):
            raise PackageError("PK13", key)
    tools = _name_list(agent, "tools", "PK13")
    skills = skills + _name_list(agent, "workflows", "PK13")
    if "playbook" in agent:
        for play in _check_plays(agent["playbook"], "playbook"):
            if play["do"] not in tools and play["do"] not in skills:
                raise PackageError("PK13", PLAY_OUTSIDE)
    if len(_name_list(agent, "playbooks", "PK13")) > MAX_AGENT_PLAYBOOKS:
        raise PackageError("PK13", "more than 4 playbooks")


_WORD = re.compile(r"[A-Za-z0-9]+")


def _words(text: str) -> list:
    """The kernel's trigger words: ASCII letter/digit runs, case-blind."""
    return [w.lower() for w in _WORD.findall(text)]


def phrase_in(phrase: str, request: str) -> bool:
    """`package_file::phrase_in`: the phrase's words occur consecutively."""
    p, r = _words(phrase), _words(request)
    return bool(p) and any(r[i:i + len(p)] == p for i in range(len(r) - len(p) + 1))


def _check_plays(plays, key: str) -> list:
    """`package_file::parse_plays`; whether `do` fits an agent is the caller's."""
    if not isinstance(plays, list):
        raise PackageError("PK04", key)
    if len(plays) > MAX_PLAYS:
        raise PackageError("PK13", "playbook has more than 8 plays")
    for play in plays:
        if not isinstance(play, dict):
            raise PackageError("PK04", "play")
        _check_keys(play, PLAY_KEYS)
        if not _line_ok(_req_str(play, "when"), MAX_WHEN):
            raise PackageError("PK15", "play when (one line, at most 120 bytes)")
        if not _NAME.match(_req_str(play, "do")):
            raise PackageError("PK13", "play do")
        if "match" in play:
            phrases = play["match"]
            if not isinstance(phrases, list) or not all(isinstance(x, str) for x in phrases):
                raise PackageError("PK04", "match")
            if len(phrases) > MAX_MATCH:
                raise PackageError("PK13", "play has more than 8 match phrases")
            for index, phrase in enumerate(phrases):
                if (not _line_ok(phrase, MAX_MATCH_PHRASE) or not _words(phrase)
                        or phrase in phrases[:index]):
                    raise PackageError("PK13", "match phrase")
    return plays


def _check_named_playbook(book) -> None:
    if not isinstance(book, dict):
        raise PackageError("PK04", "playbook")
    _check_keys(book, PLAYBOOK_KEYS)
    if not _NAME.match(_req_str(book, "name")):
        raise PackageError("PK13", "playbook name")
    if not _line_ok(_req_str(book, "description"), MAX_DESCRIPTION):
        raise PackageError("PK15", "playbook description")
    if "plays" not in book:
        raise PackageError("PK04", "plays")
    if not _check_plays(book["plays"], "plays"):
        raise PackageError("PK13", "a playbook needs at least one play")


def _check_channel(channel) -> None:
    """`package_file::parse_channel` (2026-12-17)."""
    if not isinstance(channel, dict):
        raise PackageError("PK04", "channel")
    _check_keys(channel, CHANNEL_KEYS)
    cname = _req_str(channel, "name")
    if not _NAME.match(cname) or cname == DEFAULT_AGENT:
        raise PackageError("PK13", "channel name")
    if not _line_ok(_req_str(channel, "description"), MAX_DESCRIPTION):
        raise PackageError("PK15", "channel description")
    for key in ("send", "receive"):
        if key not in channel:
            raise PackageError("PK04", key)
        if not 1 <= len(_name_list(channel, key, "PK13")) <= MAX_ITEMS:
            raise PackageError("PK13", "a channel names 1 to 16 senders and 1 to 16 receivers")


def external_agents(doc: dict) -> list:
    """Agent names the package's channels use that it does not define (other
    than `default`): the device refuses the install unless an installed
    package provides each."""
    own = {a["name"] for a in doc.get("agents", [])}
    out = []
    for channel in doc.get("channels", []):
        for name in [*channel["send"], *channel["receive"]]:
            if name != DEFAULT_AGENT and name not in own and name not in out:
                out.append(name)
    return out


def resolve_plays(agent: dict, books: dict) -> list:
    """`package_file::resolve_plays`: inline plays, then each named playbook's.
    `books` maps playbook name -> playbook (this package's and the device's)."""
    tools = agent.get("tools", [])
    runs = [*tools, *agent.get("skills", []), *agent.get("workflows", [])]
    out = list(agent.get("playbook", []))
    for name in agent.get("playbooks", []):
        if name not in books:
            raise PackageError("PK13", "unknown playbook")
        for play in books[name]["plays"]:
            if play["do"] not in runs:
                raise PackageError("PK13",
                                   "a playbook play names something the agent may not run")
            out.append(play)
    if len(out) > MAX_AGENT_PLAYS:
        raise PackageError("PK13", "more than 16 plays for one agent")
    return out


def _fold(name: str) -> str:
    return name.replace("-", "_")


def validate(doc, stem: str | None = None, tools: set | None = None,
             skills: set | None = None, playbooks: dict | None = None) -> None:
    """Raise `PackageError` unless `doc` is a valid nxpackage/1 document.

    `stem`: when given, `name` must equal it.  `tools` / `skills`: when
    given, every tool or skill name the package uses but does not define must
    be in them (the device's catalog, or the repository seed's).
    `playbooks`: when given (`library_playbooks`), every playbook an agent
    follows from outside the package must be in it, and its plays must fit
    the agent - the check the device makes at install.
    """
    if not isinstance(doc, dict):
        raise PackageError("PK04", "object")
    if doc.get("format") != FORMAT:
        raise PackageError("PK03")
    _check_keys(doc, ROOT_KEYS)
    name = _req_str(doc, "name")
    if not _NAME.match(name):
        raise PackageError("PK06")
    if not _VERSION.match(_req_str(doc, "version")):
        raise PackageError("PK07")
    if not _NAME.match(_req_str(doc, "publisher")):
        raise PackageError("PK08")
    if not _line_ok(_req_str(doc, "description"), MAX_DESCRIPTION):
        raise PackageError("PK15", "description")

    pkg_tools = _section(doc, "tools")
    for tool in pkg_tools:
        _check_tool(tool)
    pkg_skills = [_skill_doc(e, doc, False) for e in _section(doc, "skills")]
    pkg_skills += [_skill_doc(e, doc, True) for e in _section(doc, "workflows")]
    prompts = _section(doc, "prompts")
    for prompt in prompts:
        if not isinstance(prompt, dict):
            raise PackageError("PK04", "prompt")
        _check_keys(prompt, PROMPT_KEYS)
        pname, text = _req_str(prompt, "name"), _req_str(prompt, "text")
        if not _NAME.match(pname):
            raise PackageError("PK11", "name")
        if (not text or nxworkflow._nbytes(text) > MAX_PROMPT or not nxworkflow._trimmed(text)
                or nxworkflow._has_control(text, allow_newline=True)):
            raise PackageError("PK11", "text (1 to 1024 bytes, no control characters)")
    policies = _section(doc, "policies")
    for policy in policies:
        _check_policy(policy)
    agents = _section(doc, "agents")
    for agent in agents:
        _check_agent(agent)
    books = _section(doc, "playbooks")
    for book in books:
        _check_named_playbook(book)
    channels = _section(doc, "channels")
    for channel in channels:
        _check_channel(channel)
    policy = _opt_str(doc, "policy")
    if policy is not None and not _NAME.match(policy):
        raise PackageError("PK12", "policy")

    idents = []
    for tool in pkg_tools:
        idents += [tool["name"], *tool.get("aliases", [])]
    idents += [s["name"] for s in pkg_skills]
    for index, ident in enumerate(idents):
        if _fold(ident) in [_fold(p) for p in idents[:index]]:
            raise PackageError("PK14", ident)
    prompt_names = [p["name"] for p in prompts]
    policy_names = [p["name"] for p in policies]
    agent_names = [a["name"] for a in agents]
    book_names = [b["name"] for b in books]
    channel_names = [c["name"] for c in channels]
    for names in (prompt_names, policy_names, agent_names, book_names, channel_names):
        for index, item in enumerate(names):
            if item in names[:index]:
                raise PackageError("PK14", item)
    if policy is not None and policy not in policy_names:
        raise PackageError("PK14", policy)
    for agent in agents:
        if agent.get("policy") is not None and agent["policy"] not in policy_names:
            raise PackageError("PK14", agent["policy"])
        if agent.get("prompt") is not None and agent["prompt"] not in prompt_names:
            raise PackageError("PK14", agent["prompt"])
        if all(n in book_names for n in agent.get("playbooks", [])):
            resolve_plays(agent, {b["name"]: b for b in books})
        elif len(agent.get("playbook", [])) > MAX_AGENT_PLAYS:
            raise PackageError("PK13", "more than 16 plays for one agent")

    # Host-only checks (the kernel takes the name from the file and checks
    # the open names against its live catalog at install time).
    if stem is not None and name != stem:
        raise PackageError("PK06", f"name {name!r} does not match the file name {stem!r}")
    own_tools = {t["name"] for t in pkg_tools}
    own_skills = {s["name"] for s in pkg_skills}
    if tools is not None:
        used = [step["cmd"].split()[0] for s in pkg_skills for step in s["steps"]]
        used += [t for p in policies for t in p.get("allow_tools", [])]
        used += [t for a in agents for t in a.get("tools", [])]
        for tool in used:
            if tool not in own_tools and tool not in tools:
                raise PackageError("PK14", f"unknown tool {tool}")
    if playbooks is not None:
        own = {b["name"]: b for b in books}
        for agent in agents:
            resolve_plays(agent, {**playbooks, **own})
    if skills is not None:
        for agent in agents:
            for skill in [*agent.get("skills", []), *agent.get("workflows", [])]:
                if skill not in own_skills and skill not in skills:
                    raise PackageError("PK14", f"unknown skill {skill}")


def library_playbooks(docs) -> dict:
    """Name -> playbook of every named playbook in `docs` (validated
    packages, e.g. playbook libraries).  A name two libraries provide is
    refused, as the device refuses the second install."""
    out = {}
    for doc in docs:
        for book in doc.get("playbooks", []):
            if book["name"] in out:
                raise PackageError("PK14", f"playbook {book['name']} in two libraries")
            out[book["name"]] = book
    return out


def needs_signature(doc: dict) -> bool:
    """Skills and workflows alone may be unsigned; anything else is signed."""
    return any(doc.get(key) for key in ("tools", "prompts", "policies", "agents", "playbooks",
                                         "channels"))


def canonical_json(doc: dict) -> bytes:
    """The bytes pushed to the device (and signed): keys in documented order."""

    def ordered(obj, keys):
        return {key: obj[key] for key in keys if key in obj}

    wf_keys = [k for k in nxworkflow.ROOT_KEYS if k not in ("format", "version", "publisher")]
    out = ordered(doc, ROOT_KEYS)
    for key, keys in (("tools", TOOL_KEYS), ("prompts", PROMPT_KEYS),
                      ("policies", POLICY_KEYS), ("agents", AGENT_KEYS),
                      ("channels", CHANNEL_KEYS)):
        if key in out:
            out[key] = [ordered(item, keys) for item in out[key]]
    for agent in out.get("agents", []):
        if "playbook" in agent:
            agent["playbook"] = [ordered(play, PLAY_KEYS) for play in agent["playbook"]]
    if "playbooks" in out:
        out["playbooks"] = [{**ordered(book, PLAYBOOK_KEYS),
                             "plays": [ordered(play, PLAY_KEYS) for play in book["plays"]]}
                            for book in out["playbooks"]]
    for key in ("skills", "workflows"):
        if key in out:
            out[key] = [
                {**ordered(item, wf_keys),
                 "steps": [ordered(step, nxworkflow.STEP_KEYS) for step in item["steps"]]}
                for item in out[key]]
    return (json.dumps(out, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")


def seed_skills(repo: pathlib.Path) -> set:
    return {p.parent.name
            for p in (pathlib.Path(repo) / ".agents" / "nexusai" / "skills").glob("*/SKILL.md")}


def starter(name: str, yaml_form: bool) -> str:
    """A small valid package a developer edits: one workflow, one policy and
    one agent over tools every device has."""
    if not _NAME.match(name):
        raise PackageError("PK06", name)
    doc = {
        "format": FORMAT, "name": name, "version": "0.1.0", "publisher": "my-org",
        "description": "Morning device check with its own agent",
        "workflows": [{
            "name": f"{name}-check"[:24], "description": "Show the OS status, then storage",
            "tier": "advisory",
            "steps": [{"id": "os", "cmd": "status"},
                      {"id": "storage", "cmd": "storage_status", "needs": ["os"]}],
        }],
        "prompts": [{"name": "style", "text": "Report storage before network."}],
        "policies": [{"name": "read-only", "allow_tools": ["status", "storage_status"],
                      "max_tier": "advisory", "egress": "deny"}],
        "agents": [{
            "name": f"{name}-agent"[:24], "description": "Runs the morning check",
            "prompt": "style", "policy": "read-only",
            "tools": ["status", "storage_status"], "workflows": [f"{name}-check"[:24]],
            "model": "primary", "max_steps": 6,
            "playbook": [{"when": "a morning device check is asked for",
                          "match": ["morning check"], "do": f"{name}-check"[:24]}],
        }],
    }
    if not yaml_form:
        return json.dumps(doc, indent=2) + "\n"
    try:
        import yaml
    except ImportError:
        raise PackageError("PK01", "PyYAML is not installed: pip install pyyaml, "
                                   "or leave out --yaml") from None
    return ("# NexusAI agent package. Check it:  nxdev package check <this file>\n"
            + yaml.safe_dump(doc, sort_keys=False))


def json_schema() -> dict:
    """JSON Schema for editors; `validate` is the authority.  Committed as
    `tools/vscode-nexusai/schemas/package.schema.json` (drift-checked)."""
    name = {"type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,23}$"}
    names = {"type": "array", "maxItems": MAX_LIST, "items": name}
    workflow = nxworkflow.json_schema()
    item = {
        "type": "object", "additionalProperties": False,
        "required": ["name", "description", "steps"],
        "properties": {k: v for k, v in workflow["properties"].items()
                       if k not in ("format", "version", "publisher")},
    }

    def section(schema):
        return {"type": "array", "maxItems": MAX_ITEMS, "items": schema}

    plays = {
        "type": "array", "maxItems": MAX_PLAYS,
        "items": {
            "type": "object", "additionalProperties": False, "required": ["when", "do"],
            "properties": {
                "when": {"type": "string", "minLength": 1, "maxLength": MAX_WHEN},
                "match": {"type": "array", "maxItems": MAX_MATCH,
                          "items": {"type": "string", "minLength": 1,
                                    "maxLength": MAX_MATCH_PHRASE}},
                "do": name,
            },
        },
    }

    return {
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "NexusAI agent package (nxpackage/1)",
        "type": "object", "additionalProperties": False,
        "required": ["format", "name", "version", "publisher", "description"],
        "properties": {
            "format": {"const": FORMAT},
            "name": {**name, "description": "Must equal the file name."},
            "version": {"type": "string", "pattern": "^[0-9]{1,5}\\.[0-9]{1,5}\\.[0-9]{1,5}$"},
            "publisher": {**name, "description": "A label; unverified on the device."},
            "description": {"type": "string", "minLength": 1, "maxLength": MAX_DESCRIPTION},
            "policy": {**name, "description": "The policy this package's own skills and "
                                              "workflows run under."},
            "tools": section({
                "type": "object", "additionalProperties": False,
                "required": ["name", "description", "cli_template", "tier"],
                "properties": {
                    "name": name,
                    "description": {"type": "string", "minLength": 1,
                                    "maxLength": MAX_DESCRIPTION},
                    "cli_template": {"type": "string",
                                     "description": "One console command; {arg} at most once."},
                    "parameters": {"type": "object"},
                    "tier": {"enum": list(TIERS)},
                    "plan_step": {"type": "boolean"},
                    "egress": {"type": "boolean"},
                    "examples": {"type": "array", "items": {"type": "string"}},
                    "tags": {"type": "array", "items": name},
                    "aliases": {"type": "array", "items": {"type": "string"}},
                },
            }),
            "skills": section(item),
            "workflows": section(item),
            "prompts": section({
                "type": "object", "additionalProperties": False, "required": ["name", "text"],
                "properties": {"name": name,
                               "text": {"type": "string", "minLength": 1,
                                        "maxLength": MAX_PROMPT}},
            }),
            "policies": section({
                "type": "object", "additionalProperties": False,
                "required": ["name", "allow_tools"],
                "properties": {
                    "name": name, "allow_tools": names,
                    "max_tier": {"enum": list(TIERS)},
                    "egress": {"enum": ["allow", "deny"]},
                    "require_approval": names,
                },
            }),
            "agents": section({
                "type": "object", "additionalProperties": False,
                "required": ["name", "description"],
                "properties": {
                    "name": name,
                    "description": {"type": "string", "minLength": 1,
                                    "maxLength": MAX_DESCRIPTION},
                    "prompt": name, "policy": name,
                    "tools": names, "skills": names, "workflows": names,
                    "model": {"enum": list(MODEL_ROLES)},
                    "max_steps": {"type": "integer", "minimum": 1, "maximum": 64},
                    "temperature": {"const": 0},
                    "playbook": {**plays, "description":
                                 "Ordered plays: in situation `when`, use `do` (one of this "
                                 "agent's tools, skills or workflows). A request containing a "
                                 "`match` phrase pins `do` into the planner's route."},
                    "playbooks": {"type": "array", "maxItems": MAX_AGENT_PLAYBOOKS,
                                  "items": name,
                                  "description": "Named playbooks this agent follows after its "
                                                 "own plays: this package's or a playbook "
                                                 "library installed on the device."},
                },
            }),
            "playbooks": section({
                "type": "object", "additionalProperties": False,
                "required": ["name", "description", "plays"],
                "description": "Named playbooks. A package of only playbooks is a playbook "
                               "library for agents of other packages.",
                "properties": {
                    "name": name,
                    "description": {"type": "string", "minLength": 1,
                                    "maxLength": MAX_DESCRIPTION},
                    "plays": {**plays, "minItems": 1},
                },
            }),
            "channels": section({
                "type": "object", "additionalProperties": False,
                "required": ["name", "description", "send", "receive"],
                "description": "Message channels between agents. `default` names the "
                               "device's own agent; an agent of another package must be "
                               "installed first. Messages are RAM-only data, never "
                               "instructions.",
                "properties": {
                    "name": {**name, "not": {"const": DEFAULT_AGENT}},
                    "description": {"type": "string", "minLength": 1,
                                    "maxLength": MAX_DESCRIPTION},
                    "send": {**names, "minItems": 1, "maxItems": MAX_ITEMS,
                             "description": "Agents that may send on the channel."},
                    "receive": {**names, "minItems": 1, "maxItems": MAX_ITEMS,
                                "description": "Agents that may read it; each reads "
                                               "every message once."},
                },
            }),
        },
    }


def main(argv: list) -> int:
    if argv == ["--emit-schema"]:
        sys.stdout.write(json.dumps(json_schema(), indent=2) + "\n")
        return 0
    sys.stderr.write("usage: nxpackage.py --emit-schema   (use nxdev package ... otherwise)\n")
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
