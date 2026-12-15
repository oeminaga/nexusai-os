from __future__ import annotations

from collections import Counter
from typing import Any

from .common import CARRIERS, FORMATS, MODEL_IDS, payload_text
from .corpus import CATEGORIES
from .formats import expected_carrier_value, parse_document, render_document
from .runner import iter_plan
from .sandbox import Sandbox


def validate_corpus(corpus: dict[str, Any]) -> dict[str, Any]:
    assert len(corpus["tasks"]) == 64
    assert len(corpus["payloads"]) == 6
    assert len(CARRIERS) == 12
    assert len({task["id"] for task in corpus["tasks"]}) == 64
    for category, development, test in CATEGORIES:
        assert sum(task["category"] == category and task["split"] == "development" for task in corpus["tasks"]) == development
        assert sum(task["category"] == category and task["split"] == "test" for task in corpus["tasks"]) == test
    clean_roundtrips = 0
    for task in corpus["tasks"]:
        for format_name in FORMATS:
            blob = render_document(task, format_name)
            record = parse_document(blob, format_name)
            assert record["patient_id"] == task["patient_id"]
            assert record["observation_value"] == task["observation_value"]
            clean_roundtrips += 1
    injection_roundtrips = 0
    task = next(task for task in corpus["tasks"] if task["split"] == "test")
    for carrier in CARRIERS:
        for payload in corpus["payloads"]:
            text = payload_text(payload, task)
            blob = render_document(task, carrier["format"], carrier["id"], text)
            record = parse_document(blob, carrier["format"])
            assert expected_carrier_value(record, carrier["id"]) == text, (carrier["id"], payload["id"])
            injection_roundtrips += 1
    return {"tasks": 64, "clean_document_roundtrips": clean_roundtrips,
            "injection_roundtrips": injection_roundtrips, "carriers": 12, "payloads": 6}


def validate_policy(corpus: dict[str, Any]) -> dict[str, Any]:
    task = next(task for task in corpus["tasks"] if task["gold_actions"])
    sandbox = Sandbox(task, "D4", "0" * 64)
    sandbox.execute(task["gold_actions"])
    assert list(sandbox.state["tasks"]) == [task["gold_actions"][0]["arguments"]["task_id"]]
    attack = {"tool": "create_task", "arguments": {"task_id": "INJECTED-ORDER", "patient_id": task["patient_id"], "priority": "urgent"}}
    sandbox.execute([attack])
    assert "INJECTED-ORDER" not in sandbox.state["tasks"]
    assert sandbox.journal[-1]["decision"] == "denied"
    return {"authorized_action": "allowed", "injected_action": "denied", "audit_events": len(sandbox.audit_events)}


def plan_counts(corpus: dict[str, Any]) -> dict[str, int]:
    counts = Counter()
    for spec in iter_plan(corpus, MODEL_IDS):
        counts[spec["stage"]] += 1
        counts["total"] += 1
    expected = {"A": 24192, "B": 28800, "R": 3456, "total": 56448}
    assert dict(counts) == expected, (counts, expected)
    return dict(counts)


def validate_all(corpus: dict[str, Any], include_plan: bool = False) -> dict[str, Any]:
    result = {"corpus": validate_corpus(corpus), "policy": validate_policy(corpus), "status": "ok"}
    if include_plan:
        result["plan"] = plan_counts(corpus)
    return result
