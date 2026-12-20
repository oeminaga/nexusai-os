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
        "playbook": [
            {"when": "the morning check before clinic hours is asked for",
             "match": ["morning check", "before clinic"], "do": "ward-morning-check"},
            {"when": "one bed looks wrong", "match": ["bed"], "do": "acme-bed-review"},
            {"when": "the clock looks wrong", "do": "acme_time"},
        ],
        "playbooks": ["acme-ward-rounds"],
    }],
    "playbooks": [{
        "name": "acme-ward-rounds",
        "description": "What to look at on a ward round",
        "plays": [{"when": "a ward round is asked for", "match": ["ward round"],
                   "do": "acme-bed-review"}],
    }],
    # A channel between this package's agent and the device's own (2026-12-17).
    "channels": [{
        "name": "ward-handoff",
        "description": "Ward round notes between the ward agent and the device agent",
        "send": ["acme-ward-agent", "default"],
        "receive": ["acme-ward-agent", "default"],
    }],
}
# A playbook LIBRARY: named playbooks only, over seed skills, for agents of
# other packages (2026-12-17).
LIBRARY = {
    "format": "nxpackage/1",
    "name": "ops-playbooks",
    "version": "1.0.0",
    "publisher": "nexusai",
    "description": "Shared playbooks for device operations agents",
    "playbooks": [{
        "name": "device-triage",
        "description": "First look when something on the device is wrong",
        "plays": [
            {"when": "the device is slow or misbehaving", "match": ["slow", "health"],
             "do": "system-health"},
            {"when": "storage is full or failing", "match": ["disk", "storage"],
             "do": "storage-health"},
            {"when": "the network is unreachable", "match": ["network", "offline"],
             "do": "net-check"},
        ],
    }, {
        "name": "security-triage",
        "description": "First look after a security concern",
        "plays": [
            {"when": "a security concern is raised", "match": ["security", "intrusion"],
             "do": "security-check"},
            {"when": "logs are asked for after an incident", "match": ["incident"],
             "do": "incident-collect"},
        ],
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
    put(HERE / "accept" / "library.json", json.dumps(LIBRARY, indent=1) + "\n")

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
    bad("playbook-do-outside-agent", "PK13",
        setk("agents", 0, "playbook", 0, "do", "fw_status"))
    bad("playbook-when-two-lines", "PK15",
        setk("agents", 0, "playbook", 0, "when", "a\nb"))
    bad("playbook-when-too-long", "PK15",
        setk("agents", 0, "playbook", 0, "when", "x" * 121))
    bad("playbook-no-do", "PK04", delk("agents", 0, "playbook", 0, "do"))
    bad("playbook-unknown-key", "PK05", setk("agents", 0, "playbook", 0, "then", "x"))
    bad("playbook-not-array", "PK04", setk("agents", 0, "playbook", {}))
    bad("playbook-too-many-plays", "PK13",
        setk("agents", 0, "playbook",
             [{"when": f"case {i}", "do": "acme_time"} for i in range(9)]))
    bad("playbook-match-no-words", "PK13",
        setk("agents", 0, "playbook", 0, "match", ["--"]))
    bad("playbook-match-twice", "PK13",
        setk("agents", 0, "playbook", 0, "match", ["bed", "bed"]))
    bad("playbook-match-too-many", "PK13",
        setk("agents", 0, "playbook", 0, "match", [f"w{i}" for i in range(9)]))
    bad("playbook-named-twice", "PK14",
        lambda d: d["playbooks"].append(copy.deepcopy(d["playbooks"][0])))
    bad("playbook-no-plays", "PK13", setk("playbooks", 0, "plays", []))
    bad("playbook-missing-plays", "PK04", delk("playbooks", 0, "plays"))
    bad("playbook-unknown-key", "PK05", setk("playbooks", 0, "tags", []))
    bad("playbook-description-control", "PK15",
        setk("playbooks", 0, "description", "a\u001bb"))
    bad("playbook-play-outside-agent", "PK13",
        setk("playbooks", 0, "plays", 0, "do", "fw_status"))
    bad("agent-too-many-playbooks", "PK13",
        setk("agents", 0, "playbooks", ["a", "b", "c", "d", "e"]))
    def seventeen_plays(d):
        d["playbooks"][0]["plays"] = [{"when": f"c{i}", "do": "acme_time"} for i in range(8)]
        d["playbooks"].append({"name": "acme-extra", "description": "x",
                               "plays": [{"when": "e", "do": "acme_time"}]})
        d["agents"][0]["playbook"] += [{"when": f"d{i}", "do": "acme_time"} for i in range(5)]
        d["agents"][0]["playbooks"].append("acme-extra")
    bad("agent-too-many-plays", "PK13", seventeen_plays)
    # Bidi / C1 controls (security review 2026-12-17).
    bad("playbook-when-bidi", "PK15",
        setk("agents", 0, "playbook", 0, "when", "a \u202eb"))
    bad("description-c1-csi", "PK15", setk("description", "a \u009b2J"))
    bad("prompt-bidi-isolate", "PK11", setk("prompts", 0, "text", "a \u2066b\u2069"))
    bad("channel-unknown-key", "PK05", setk("channels", 0, "topic", "x"))
    bad("channel-named-default", "PK13", setk("channels", 0, "name", "default"))
    bad("channel-no-senders", "PK13", setk("channels", 0, "send", []))
    bad("channel-missing-receive", "PK04", delk("channels", 0, "receive"))
    bad("channel-receiver-twice", "PK13",
        setk("channels", 0, "receive", ["default", "default"]))
    bad("channel-description-control", "PK15",
        setk("channels", 0, "description", "a\u001bb"))
    bad("channel-named-twice", "PK14",
        lambda d: d["channels"].append(copy.deepcopy(d["channels"][0])))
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
