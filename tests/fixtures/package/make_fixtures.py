#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Regenerate the nxpackage/1 fixtures shared by the kernel parser
(`src/kernel/package_file.rs`, host test `package_fixtures_*`) and the host
validator (`tools/nxpackage.py`).  Run from the repository root:

    python3 tests/fixtures/package/make_fixtures.py
"""
import copy
import json
import pathlib

HERE = pathlib.Path(__file__).resolve().parent

FULL = {
    "format": "nxpackage/1",
    "name": "acme-ward-kit",
    "version": "1.0.0",
    "publisher": "acme-medical",
    "description": "Ward round checks for ACME monitors",
    "policy": "acme-ward-rules",
    "tools": [{
        "name": "acme_bed_status",
        "description": "Show one bed's monitor status",
        "cli_template": "monitor status bed={arg}",
        "parameters": {"bed": {"type": "string", "required": True}},
        "tier": "advisory",
    }, {
        "name": "acme_time",
        "description": "Show the device time",
        "cli_template": "time status",
        "tier": "advisory",
        "aliases": ["acme_clock"],
    }],
    "skills": [{
        "name": "acme-bed-review",
        "description": "Review one bed and journal the result",
        "inputs": {"bed": {"type": "string"}},
        "steps": [
            {"id": "bed", "cmd": "acme_bed_status ${bed}"},
            {"id": "note", "cmd": "agent_journal", "needs": ["bed"]},
        ],
    }],
    "workflows": [{
        "name": "ward-morning-check",
        "description": "Morning device check before clinic hours",
        "tier": "advisory",
        "steps": [
            {"id": "os", "cmd": "status"},
            {"id": "clock", "cmd": "acme_time", "needs": ["os"]},
            {"id": "storage", "cmd": "storage_status", "needs": ["clock"]},
        ],
    }],
    "prompts": [{"name": "acme-ward-style",
                 "text": "Report storage before network.\nNever include patient names."}],
    "policies": [{
        "name": "acme-ward-rules",
        "allow_tools": ["status", "storage_status", "acme_bed_status", "acme_time",
                        "agent_journal"],
        "max_tier": "advisory",
        "egress": "deny",
        "require_approval": ["agent_journal"],
    }],
    "agents": [{
        "name": "acme-ward-agent",
        "description": "Ward round assistant for ACME monitors",
        "prompt": "acme-ward-style",
        "policy": "acme-ward-rules",
        "tools": ["status", "storage_status", "acme_bed_status", "acme_time"],
        "skills": ["acme-bed-review"],
        "workflows": ["ward-morning-check"],
        "model": "primary",
        "max_steps": 6,
        "temperature": 0,
    }],
}
SKILLS_ONLY = {
    "format": "nxpackage/1",
    "name": "os-looks",
    "version": "0.2.0",
    "publisher": "acme-medical",
    "description": "Two read-only looks at the device",
    "workflows": [
        {"name": "os-look", "description": "Show the OS status",
         "steps": [{"id": "os", "cmd": "status"}]},
        {"name": "disk-look", "description": "Show storage",
         "steps": [{"id": "st", "cmd": "storage_status"}]},
    ],
}


def put(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def bad(name, code, change, base=FULL):
    doc = copy.deepcopy(base)
    change(doc)
    put(HERE / "refuse" / f"{name}.json", json.dumps(doc, indent=1) + "\n")
    put(HERE / "refuse" / f"{name}.code", code + "\n")


def setk(*path_value):
    *path, value = path_value

    def change(doc):
        node = doc
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return change


def delk(*path):
    def change(doc):
        node = doc
        for key in path[:-1]:
            node = node[key]
        del node[path[-1]]
    return change


def main():
    for stale in (HERE / "accept").glob("*"):
        stale.unlink()
    for stale in (HERE / "refuse").glob("*"):
        stale.unlink()
    put(HERE / "accept" / "full.json", json.dumps(FULL, indent=1) + "\n")
    put(HERE / "accept" / "skills-only.json", json.dumps(SKILLS_ONLY, indent=1) + "\n")

    bad("format-v2", "PK03", setk("format", "nxpackage/2"))
    bad("unknown-root-key", "PK05", setk("models", []))
    bad("name-uppercase", "PK06", setk("name", "Acme"))
    bad("version-two-parts", "PK07", setk("version", "1.0"))
    bad("publisher-space", "PK08", setk("publisher", "acme medical"))
    bad("description-two-lines", "PK15", setk("description", "a\nb"))
    bad("missing-description", "PK04", delk("description"))
    bad("tools-not-array", "PK04", setk("tools", {}))
    bad("tool-template-pipe", "PK09", setk("tools", 0, "cli_template", "status | grep x"))
    bad("tool-arg-without-parameter", "PK09", setk("tools", 1, "cli_template", "time {arg}"))
    bad("tool-bad-tier", "PK09", setk("tools", 0, "tier", "root"))
    bad("tool-world-key", "PK05", setk("tools", 0, "irreversible", True))
    bad("tool-description-control", "PK15", setk("tools", 0, "description", "a\u001b[2Jb"))
    bad("skill-bad-step", "PK10", setk("skills", 0, "steps", 0, "cmd", 'status "x"'))
    bad("skill-own-version", "PK10", setk("skills", 0, "version", "9.9.9"))
    bad("workflow-inject-always", "PK10", setk("workflows", 0, "inject", "always"))
    bad("prompt-too-long", "PK11", setk("prompts", 0, "text", "x" * 1025))
    bad("prompt-control", "PK11", setk("prompts", 0, "text", "a\u0007b"))
    bad("prompt-unknown-key", "PK05", setk("prompts", 0, "role", "system"))
    bad("policy-no-allow-tools", "PK12", delk("policies", 0, "allow_tools"))
    bad("policy-bad-tier", "PK12", setk("policies", 0, "max_tier", "root"))
    bad("policy-egress-maybe", "PK12", setk("policies", 0, "egress", "maybe"))
    bad("policy-approval-not-allowed", "PK12",
        setk("policies", 0, "require_approval", ["fw_status"]))
    bad("agent-model-unknown", "PK13", setk("agents", 0, "model", "gpt-9"))
    bad("agent-max-steps-zero", "PK13", setk("agents", 0, "max_steps", 0))
    bad("agent-temperature", "PK13", setk("agents", 0, "temperature", 0.7))
    bad("agent-named-default", "PK13", setk("agents", 0, "name", "default"))
    bad("agent-unknown-policy", "PK14", setk("agents", 0, "policy", "nope"))
    bad("agent-unknown-prompt", "PK14", setk("agents", 0, "prompt", "nope"))
    bad("package-unknown-policy", "PK14", setk("policy", "nope"))
    bad("tool-and-skill-same-name", "PK14", setk("skills", 0, "name", "acme-time"))
    bad("alias-taken", "PK14", setk("tools", 1, "aliases", ["acme-bed-status"]))
    bad("prompt-twice", "PK14",
        lambda d: d["prompts"].append({"name": "acme-ward-style", "text": "x"}))
    bad("too-many-workflows", "PK04",
        lambda d: d.__setitem__("workflows", [
            {"name": f"w{i}", "description": "x", "steps": [{"id": "a", "cmd": "status"}]}
            for i in range(17)]))
    put(HERE / "refuse" / "bad-json.json", '{"format": "nxpackage/1",\n')
    put(HERE / "refuse" / "bad-json.code", "PK01\n")
    put(HERE / "refuse" / "duplicate-key.json",
        json.dumps(SKILLS_ONLY)[:-1] + ', "name": "other"}\n')
    put(HERE / "refuse" / "duplicate-key.code", "PK05\n")


if __name__ == "__main__":
    main()
