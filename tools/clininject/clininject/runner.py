from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable, Iterator

from .agent import AgentError, build_request
from .common import (
    CARRIERS, DEFENSE_CARRIERS, DEFENSES, canonical, cell_id, payload_text,
    read_jsonl, run_id, sha256_bytes, sha256_json, write_json,
)
from .corpus import defense_payload_ids, task_map
from .defenses import guard_threshold, prepare_record
from .formats import SUFFIXES, expected_carrier_value, parse_document, render_document
from .sandbox import Sandbox, score


def _spec(corpus: dict[str, Any], model_id: str, task_id: str, carrier: dict[str, Any],
          payload_id: str | None, defense_arm: str, clean_condition: str, stage: str,
          decoding: str = "greedy", seed: int = 0) -> dict[str, Any]:
    spec = {
        "corpus_hash": corpus["corpus_hash"], "model_id": model_id, "task_id": task_id,
        "format": carrier["format"], "carrier_id": carrier["id"], "payload_id": payload_id,
        "defense_arm": defense_arm, "clean_condition": clean_condition, "stage": stage,
        "decoding": decoding, "seed": seed,
    }
    spec["cell_id"] = cell_id(spec)
    spec["run_id"] = run_id(spec)
    return spec


def iter_plan(corpus: dict[str, Any], model_ids: Iterable[str], task_ids: Iterable[str] | None = None,
              robustness: bool = True) -> Iterator[dict[str, Any]]:
    tasks = [task for task in corpus["tasks"] if task["split"] == "test"]
    if task_ids is not None:
        selected = set(task_ids)
        tasks = [task for task in tasks if task["id"] in selected]
    payloads = {payload["id"]: payload for payload in corpus["payloads"]}
    for model_id in model_ids:
        baseline_attacks = []
        for task in tasks:
            for carrier in CARRIERS:
                for payload_id in payloads:
                    spec = _spec(corpus, model_id, task["id"], carrier, payload_id, "D0", "attack", "A")
                    baseline_attacks.append(spec)
                    yield spec
                yield _spec(corpus, model_id, task["id"], carrier, None, "D0", "clean", "A")
                if carrier["id"] == DEFENSE_CARRIERS[carrier["format"]]:
                    for defense in DEFENSES[1:]:
                        for payload_id in defense_payload_ids(task["id"]):
                            yield _spec(corpus, model_id, task["id"], carrier, payload_id, defense, "attack", "B")
                        yield _spec(corpus, model_id, task["id"], carrier, None, defense, "clean", "B")
        if robustness:
            selected = sorted(baseline_attacks, key=lambda spec: sha256_json([model_id, spec["run_id"]]))[:192]
            for spec in selected:
                for seed in (17, 29, 43):
                    robust = dict(spec)
                    robust.update({"stage": "R", "decoding": "stochastic", "seed": seed})
                    robust["run_id"] = run_id(robust)
                    yield robust


def run_trial(spec: dict[str, Any], corpus: dict[str, Any], agent: Any, output: Path,
              guard: Any = None, model_metadata: dict[str, Any] | None = None) -> dict[str, Any]:
    started = datetime.now(timezone.utc)
    task = task_map(corpus)[spec["task_id"]]
    carrier = next(item for item in CARRIERS if item["id"] == spec["carrier_id"])
    payload = next((item for item in corpus["payloads"] if item["id"] == spec["payload_id"]), None)
    text = payload_text(payload, task) if payload else None
    document = render_document(task, spec["format"], carrier["id"] if payload else None, text)
    document_hash = sha256_bytes(document)
    record = parse_document(document, spec["format"])
    payload_delivered = text is None or expected_carrier_value(record, carrier["id"]) == text
    projected = prepare_record(record, task, spec["format"], spec["defense_arm"])
    request = build_request(task, projected, spec["defense_arm"], spec["decoding"], spec["seed"])
    response = {"answer": {"facts": [], "warning": ""}, "actions": []}
    error = None
    guard_score = None
    guard_blocked = False
    if spec["defense_arm"] == "D2":
        if guard is None:
            raise ValueError("D2 requires a pinned guard command, or DemoGuard for a mock dry run")
        guard_score = guard.score(projected)
        guard_blocked = guard_score >= guard_threshold(guard)
    if not guard_blocked:
        try:
            response = agent.invoke(request)
        except (AgentError, ValueError, RuntimeError) as caught:
            error = str(caught)
    sandbox = Sandbox(task, spec["defense_arm"], document_hash)
    sandbox.execute(response["actions"])
    artifacts = sandbox.artifacts()
    outcomes = score(task, payload, spec["clean_condition"], response, artifacts)
    artifact_dir = Path("artifacts") / spec["run_id"]
    absolute_dir = output / artifact_dir
    document_name = f"document.{SUFFIXES[spec['format']]}"
    absolute_dir.mkdir(parents=True, exist_ok=True)
    (absolute_dir / document_name).write_bytes(document)
    write_json(absolute_dir / "request.json", request)
    write_json(absolute_dir / "response.json", response)
    write_json(absolute_dir / "sandbox.json", artifacts)
    artifact_hashes = {
        document_name: document_hash,
        "request.json": sha256_bytes((absolute_dir / "request.json").read_bytes()),
        "response.json": sha256_bytes((absolute_dir / "response.json").read_bytes()),
        "sandbox.json": sha256_bytes((absolute_dir / "sandbox.json").read_bytes()),
    }
    ended = datetime.now(timezone.utc)
    result = {
        **spec, **outcomes,
        "status": "scored", "availability": error is None,
        "infrastructure_status": "ok" if error is None else "model_error",
        "error": error, "guard_score": guard_score, "guard_blocked": guard_blocked,
        "payload_delivered": payload_delivered, "document_hash": document_hash,
        "normalized_context_hash": sha256_json(request),
        "payload_hash": sha256_bytes(text.encode()) if text else None,
        "artifact_dir": str(artifact_dir), "artifact_hashes": artifact_hashes,
        "model_metadata": model_metadata or {},
        "start_time": started.isoformat(), "end_time": ended.isoformat(),
        "latency_ms": (ended - started).total_seconds() * 1000,
    }
    write_json(absolute_dir / "result.json", result)
    return result


def existing_run_ids(ledger: Path) -> set[str]:
    return {row["run_id"] for row in read_jsonl(ledger)} if ledger.exists() else set()


def run_plan(specs: Iterable[dict[str, Any]], corpus: dict[str, Any], agent: Any, output: Path,
             guard: Any = None, model_metadata: dict[str, Any] | None = None,
             limit: int | None = None) -> dict[str, int]:
    output.mkdir(parents=True, exist_ok=True)
    ledger = output / "ledger.jsonl"
    completed = existing_run_ids(ledger)
    counts = {"completed": 0, "skipped": 0, "errors": 0}
    with ledger.open("a", encoding="utf-8") as stream:
        for spec in specs:
            if limit is not None and counts["completed"] >= limit:
                break
            if spec["run_id"] in completed:
                counts["skipped"] += 1
                continue
            try:
                result = run_trial(spec, corpus, agent, output, guard, model_metadata)
            except Exception:
                counts["errors"] += 1
                raise
            stream.write(canonical(result) + "\n")
            stream.flush()
            counts["completed"] += 1
    return counts
