#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Regenerate the nxworkflow/1 fixtures shared by the kernel parser
(`src/kernel/workflow_file.rs`, host test `workflow_fixtures_*`) and the
host validator (`tools/nxworkflow.py`).

The expected `*.skill.md` renderings are produced HERE, by code that shares
nothing with either implementation, so a rendering change must be made on
purpose in three places.  Run from the repository root:

    python3 tests/fixtures/workflow/make_fixtures.py
"""
import copy
import json
import pathlib

HERE = pathlib.Path(__file__).resolve().parent

FULL = {
    "format": "nxworkflow/1",
    "name": "ward-morning-check",
    "version": "1.0.0",
    "publisher": "acme-medical",
    "description": "Morning device check before clinic hours",
    "examples": ["run the ward morning check", "morning ward round: device check"],
    "tags": ["daily", "ward"],
    "tier": "advisory",
    "guidance": "Read-only sweep; report storage before network.",
    "steps": [
        {"id": "os", "cmd": "status"},
        {"id": "storage", "cmd": "storage_status", "needs": ["os"]},
        {"id": "note", "cmd": "agent_journal", "needs": ["storage"]},
    ],
}
MINIMAL = {
    "format": "nxworkflow/1",
    "name": "os-look",
    "version": "0.1.0",
    "publisher": "acme-medical",
    "description": "Show the OS status",
    "steps": [{"id": "os", "cmd": "status"}],
}
TWO_INPUTS = {
    "format": "nxworkflow/1",
    "name": "topic-lookup",
    "version": "2.10.3",
    "publisher": "acme_medical",
    "description": "Look a topic up in the handbook, then in the RAG store",
    "inject": "never",
    "inputs": {"topic": {"type": "string"}, "second": {"type": "string"}},
    "steps": [
        {"id": "hb", "cmd": "handbook_search ${topic}"},
        {"id": "rag", "cmd": "rag_query ${second}", "needs": ["hb"]},
    ],
}


def render(doc):
    lines = ["---", f"name: {doc['name']}", f"description: {doc['description']}",
             f"version: {doc['version']}", f"publisher: {doc['publisher']}",
             "origin: workflow"]
    if doc.get("examples"):
        lines.append("examples:")
        lines += [f"  - {e}" for e in doc["examples"]]
    if doc.get("tags"):
        lines.append("tags: [" + ", ".join(doc["tags"]) + "]")
    lines.append(f"inject: {doc.get('inject', 'on-match')}")
    lines.append(f"tier: {doc.get('tier', 'staged')}")
    if doc.get("inputs"):
        lines.append("params:")
        lines += [f"  {n}: {{ type: string, required: true }}" for n in doc["inputs"]]
    steps = []
    for s in doc["steps"]:
        t = f'{{"id":"{s["id"]}","cmd":"{s["cmd"]}"'
        if s.get("needs"):
            t += ',"needs":[' + ",".join(f'"{n}"' for n in s["needs"]) + "]"
        steps.append(t + "}")
    dag = f'{{"name":"{doc["name"]}","steps":[' + ",".join(steps) + "]}"
    body = ""
    if doc.get("guidance"):
        body += doc["guidance"] + "\n\n"
    body += "```json\n" + dag + "\n```\n"
    lines.append(f"cost_tokens: {len(body.encode()) // 4}")
    lines.append("---")
    return "\n".join(lines) + "\n" + body


def put(path, text):
    path.write_text(text, encoding="utf-8")


def bad(name, code, mutate, base=FULL):
    doc = copy.deepcopy(base)
    mutate(doc)
    put(HERE / "refuse" / f"{name}.json", json.dumps(doc, indent=2) + "\n")
    put(HERE / "refuse" / f"{name}.code", code + "\n")


def main():
    for name, doc in (("full", FULL), ("minimal", MINIMAL), ("two-inputs", TWO_INPUTS)):
        put(HERE / "accept" / f"{name}.json", json.dumps(doc, indent=2) + "\n")
        put(HERE / "accept" / f"{name}.skill.md", render(doc))

    def setk(k, v):
        return lambda d: d.__setitem__(k, v)

    bad("format-v2", "WF03", setk("format", "nxworkflow/2"))
    bad("format-missing", "WF03", lambda d: d.pop("format"))
    bad("missing-description", "WF04", lambda d: d.pop("description"))
    bad("steps-not-array", "WF04", setk("steps", "status"))
    bad("unknown-key", "WF05", setk("schedule", "daily"))
    bad("unknown-step-key", "WF05", lambda d: d["steps"][0].__setitem__("shell", "x"))
    bad("name-uppercase", "WF06", setk("name", "Ward-Check"))
    bad("name-too-long", "WF06", setk("name", "a" * 25))
    bad("version-two-parts", "WF07", setk("version", "1.0"))
    bad("version-letters", "WF07", setk("version", "1.0.0-rc1"))
    bad("publisher-space", "WF08", setk("publisher", "ACME Medical"))
    bad("steps-empty", "WF09", setk("steps", []))
    bad("dup-id", "WF09", lambda d: d["steps"][1].__setitem__("id", "os"))
    bad("forward-needs", "WF09", lambda d: d["steps"][0].__setitem__("needs", ["note"]))
    bad("cycle", "WF09", lambda d: d["steps"][0].__setitem__("needs", ["os"]))
    bad("unknown-needs", "WF09", lambda d: d["steps"][1].__setitem__("needs", ["nope"]))
    bad("cmd-quote", "WF09", lambda d: d["steps"][0].__setitem__("cmd", 'status "x"'))
    bad("cmd-skill", "WF09", lambda d: d["steps"][0].__setitem__("cmd", "skill net-check"))
    bad("cmd-fence", "WF09", lambda d: d["steps"][0].__setitem__("cmd", "status ```"))
    # Two faults in one file: host and device must name the same one.
    bad("two-faults-step-before-input", "WF09", lambda d: (
        d["steps"][0].__setitem__("cmd", "handbook_search ${nope}"),
        d["steps"][1].__setitem__("id", "bad id")))
    bad("unused-input", "WF10", setk("inputs", {"topic": {"type": "string"}}))
    bad("undeclared-placeholder", "WF10",
        lambda d: d["steps"][0].__setitem__("cmd", "handbook_search ${topic}"))
    bad("input-type-int", "WF10",
        lambda d: d["inputs"]["topic"].__setitem__("type", "int"), base=TWO_INPUTS)
    bad("input-required-key", "WF10",
        lambda d: d["inputs"]["topic"].__setitem__("required", False), base=TWO_INPUTS)
    bad("description-two-lines", "WF11", setk("description", "line one\nline two"))
    bad("description-quoted", "WF11", setk("description", '"Morning check"'))
    bad("tag-comma", "WF11", setk("tags", ["daily,ward"]))
    bad("guidance-fence", "WF11", setk("guidance", "see ```json here"))
    # Bidi / C1 controls (security review 2026-12-17).
    bad("description-bidi", "WF11", setk("description", "Morning \u202echeck"))
    bad("guidance-c1-csi", "WF11", setk("guidance", "see \u009b2J here"))
    bad("example-quoted", "WF11", setk("examples", ["'run it'"]))
    bad("inject-always", "WF12", setk("inject", "always"))
    bad("tier-root", "WF12", setk("tier", "root"))
    put(HERE / "refuse" / "bad-json.json", '{"format": "nxworkflow/1",\n')
    put(HERE / "refuse" / "bad-json.code", "WF01\n")
    put(HERE / "refuse" / "duplicate-key.json",
        json.dumps(MINIMAL)[:-1] + ', "name": "other"}\n')
    put(HERE / "refuse" / "duplicate-key.code", "WF05\n")


if __name__ == "__main__":
    main()
