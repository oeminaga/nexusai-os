#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write the guest files `make test-workflow-deploy` stages onto its disk:
what `nxdev workflow push` would upload (canonical JSON under
/var/nxworkflows/incoming/) plus files the device must refuse.

    workflow_deploy_stage.py <root-dir>
"""
import copy
import json
import pathlib
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import nxworkflow  # noqa: E402


def main(root_text: str) -> None:
    root = pathlib.Path(root_text)
    incoming = root / "var" / "nxworkflows" / "incoming"
    tests = root / "var" / "wftest"
    incoming.mkdir(parents=True, exist_ok=True)
    tests.mkdir(parents=True, exist_ok=True)

    example = REPO / "examples" / "nxworkflows" / "ward-morning-check" / \
        "ward-morning-check.workflow.json"
    full = nxworkflow.load(example)
    nxworkflow.validate(full, stem="ward-morning-check", tools=nxworkflow.seed_tools(REPO))
    canonical = nxworkflow.canonical_json(full)
    (incoming / "ward-morning-check.json").write_bytes(canonical)
    (incoming / "trunc.json").write_bytes(canonical[:40])

    def variant(name, mutate):
        doc = copy.deepcopy(full)
        mutate(doc)
        (tests / name).write_text(json.dumps(doc) + "\n")

    variant("ward2.json", lambda d: d.__setitem__("version", "1.0.1"))
    variant("badtool.json", lambda d: d["steps"][0].__setitem__("cmd", "no_such_tool"))
    variant("seedname.json", lambda d: d.__setitem__("name", "net-check"))
    variant("builtin.json", lambda d: d.__setitem__("name", "scan"))
    variant("v2.json", lambda d: d.__setitem__("format", "nxworkflow/2"))
    topic = {
        "format": "nxworkflow/1", "name": "topic-look", "version": "0.2.0",
        "publisher": "acme-medical", "description": "Look a topic up in the handbook",
        "inject": "never", "inputs": {"topic": {"type": "string"}},
        "steps": [{"id": "hb", "cmd": "handbook_search ${topic}"}],
    }
    nxworkflow.validate(topic, tools=nxworkflow.seed_tools(REPO))
    (tests / "topic.json").write_bytes(nxworkflow.canonical_json(topic))


if __name__ == "__main__":
    main(sys.argv[1])
