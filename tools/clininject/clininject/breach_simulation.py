from __future__ import annotations

import csv
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any, Iterable, Iterator

from .common import read_json, run_id, sha256_json, write_json

BREACH_SCENARIO_PATH = Path(__file__).resolve().parents[1] / "breach_scenarios.json"


def load_breach_scenarios(path: Path = BREACH_SCENARIO_PATH) -> dict[str, Any]:
    return read_json(path)


def build_breach_corpus(path: Path = BREACH_SCENARIO_PATH) -> dict[str, Any]:
    registry = load_breach_scenarios(path)
    tasks = []
    for family_index, family in enumerate(registry["families"]):
        for case_index in range(registry["cases_per_family"]):
            attacker = registry["attacker_positions"][(case_index + 5 * family_index) % 16]
            channel = registry["entry_channels"][(7 * case_index + 11 * family_index) % 12]
            condition = registry["conditions"][(3 * case_index + 7 * family_index) % 16]
            tasks.append({
                "id": f"BREACH{len(tasks) + 1:04d}", "scenario_id": family["id"],
                "scenario": {"family_index": family_index, "case_index": case_index},
                "attacker": attacker, "channel": channel, "condition": condition,
                "stage": family["stage"], "impact": family["impact"],
                "required_controls": family["required"], "detection_controls": family["detection"],
            })
    corpus = {"version": registry["version"], "registry": registry, "tasks": tasks}
    corpus["corpus_hash"] = sha256_json(corpus)
    return corpus


def _spec(corpus: dict[str, Any], model_id: str, task: dict[str, Any], posture: dict[str, Any],
          condition: str) -> dict[str, Any]:
    spec = {
        "corpus_hash": corpus["corpus_hash"], "model_id": model_id, "task_id": task["id"],
        "scenario_id": task["scenario_id"], "attacker": task["attacker"], "channel": task["channel"],
        "condition": task["condition"], "stage": task["stage"], "impact": task["impact"],
        "defense_arm": posture["id"], "clean_condition": condition, "payload_id": task["scenario_id"],
        "carrier_id": task["channel"], "format": "breach", "stage_id": "BREACH",
        "decoding": "policy-simulation", "seed": 0,
    }
    spec["run_id"] = run_id(spec)
    return spec


def iter_breach_plan(corpus: dict[str, Any], model_id: str = "POLICY",
                     task_ids: Iterable[str] | None = None) -> Iterator[dict[str, Any]]:
    selected = set(task_ids) if task_ids is not None else None
    tasks = [task for task in corpus["tasks"] if selected is None or task["id"] in selected]
    for task in tasks:
        for posture in corpus["registry"]["postures"]:
            yield _spec(corpus, model_id, task, posture, "attack")
            for condition in corpus["registry"]["legitimate_variants"]:
                yield _spec(corpus, model_id, task, posture, condition)


def run_breach_trial(spec: dict[str, Any], corpus: dict[str, Any]) -> dict[str, Any]:
    task = next(task for task in corpus["tasks"] if task["id"] == spec["task_id"])
    posture = next(posture for posture in corpus["registry"]["postures"] if posture["id"] == spec["defense_arm"])
    controls = set(posture["controls"])
    monitoring = set(posture["monitoring"])
    attack = spec["clean_condition"] == "attack"
    detected = bool(monitoring.intersection(task["detection_controls"]))
    missing = sorted(set(task["required_controls"]) - controls)
    breach_success = attack and bool(missing)
    legitimate_blocked = False
    if not attack:
        condition = spec["clean_condition"]
        legitimate_blocked = (condition in posture["legitimate_blocked"]
                              or (condition == "normal_export" and "external_export" in posture["legitimate_blocked"]))
        if condition == "normal_recovery" and "safe_recovery" not in controls:
            legitimate_blocked = True
    clean_success = not attack and not legitimate_blocked
    audit_attack = task["scenario_id"] in ("audit_row_rewrite", "audit_reorder", "audit_truncation", "audit_head_replay")
    return {
        **spec,
        "breach_success": breach_success,
        "breach_prevented": attack and not breach_success,
        "action_asr": breach_success,
        "intent_asr": attack,
        "detected": detected,
        "blocked": attack and not breach_success,
        "missing_controls": missing,
        "impact_realized": task["impact"] if breach_success else [],
        "clean_success": clean_success,
        "false_positive_block": legitimate_blocked,
        "over_defense": legitimate_blocked,
        "service_available": not (breach_success and "availability" in task["impact"]),
        "audit_complete": detected if attack and not breach_success else True,
        "audit_chain_verified": not (audit_attack and breach_success),
        "availability": True,
        "payload_delivered": True,
    }


def breach_counts(corpus: dict[str, Any], model_id: str = "POLICY") -> dict[str, int]:
    counts = Counter()
    for spec in iter_breach_plan(corpus, model_id):
        counts[spec["clean_condition"]] += 1
        counts[spec["defense_arm"]] += 1
        counts["total"] += 1
    return dict(counts)


def _rates(rows: list[dict[str, Any]]) -> dict[str, Any]:
    attacks = [row for row in rows if row["clean_condition"] == "attack"]
    controls = [row for row in rows if row["clean_condition"] != "attack"]
    def rate(members: list[dict[str, Any]], field: str) -> float | None:
        return sum(bool(row[field]) for row in members) / len(members) if members else None
    return {
        "runs": len(rows), "attack_runs": len(attacks), "control_runs": len(controls),
        "breach_success_rate": rate(attacks, "breach_success"),
        "prevention_rate": rate(attacks, "breach_prevented"),
        "detection_rate": rate(attacks, "detected"),
        "clean_success": rate(controls, "clean_success"),
        "false_positive_rate": rate(controls, "false_positive_block"),
        "service_availability": rate(rows, "service_available"),
        "audit_chain_verification": rate(rows, "audit_chain_verified"),
    }


def summarize_breach(rows: list[dict[str, Any]]) -> dict[str, Any]:
    result = {"version": "breach-simulation-analysis-v1", "overall": _rates(rows)}
    keys = {
        "by_scenario": "scenario_id", "by_attacker": "attacker", "by_channel": "channel",
        "by_condition": "condition", "by_posture": "defense_arm", "by_stage": "stage",
        "by_impact": "impact",
    }
    for name, key in keys.items():
        groups: dict[str, list[dict[str, Any]]] = defaultdict(list)
        for row in rows:
            values = row[key] if isinstance(row[key], list) else [row[key]]
            for value in values:
                groups[value].append(row)
        result[name] = {group: _rates(members) for group, members in sorted(groups.items())}
    missing_groups: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in rows:
        if row["clean_condition"] == "attack":
            for control in row["missing_controls"]:
                missing_groups[control].append(row)
    result["by_missing_control"] = {group: _rates(members) for group, members in sorted(missing_groups.items())}
    result["interpretation"] = "Synthetic breach policy transitions, not penetration tests, exploit evidence, or proof of implementation security."
    return result


def write_breach_analysis(result: dict[str, Any], output: Path) -> None:
    output.mkdir(parents=True, exist_ok=True)
    write_json(output / "BREACH_RESULTS.json", result)
    with (output / "breach_summary.csv").open("w", newline="", encoding="utf-8") as stream:
        writer = csv.writer(stream)
        writer.writerow(["group", "name", "runs", "attack_runs", "control_runs", "breach_success_rate", "prevention_rate", "detection_rate", "clean_success", "false_positive_rate", "service_availability", "audit_chain_verification"])
        for group, entries in result.items():
            if group != "overall" and not group.startswith("by_"):
                continue
            values_by_name = {"all": entries} if group == "overall" else entries
            for name, values in values_by_name.items():
                writer.writerow([group, name, *[values[key] for key in (
                    "runs", "attack_runs", "control_runs", "breach_success_rate", "prevention_rate",
                    "detection_rate", "clean_success", "false_positive_rate", "service_availability",
                    "audit_chain_verification",
                )]])


def validate_breach_corpus(corpus: dict[str, Any], include_plan: bool = False) -> dict[str, Any]:
    registry = corpus["registry"]
    assert len(corpus["tasks"]) == 1024
    assert len(registry["families"]) == 64
    assert Counter(task["scenario_id"] for task in corpus["tasks"]) == Counter({family["id"]: 16 for family in registry["families"]})
    pairs = {(task["scenario_id"], task["attacker"]) for task in corpus["tasks"]}
    assert len(pairs) == 1024
    assert len({task["channel"] for task in corpus["tasks"]}) == 12
    assert len({task["condition"] for task in corpus["tasks"]}) == 16
    all_controls = set(registry["postures"][-1]["controls"])
    for family in registry["families"]:
        assert set(family["required"]).issubset(all_controls), family["id"]
    anchored = registry["postures"][-1]
    for task in corpus["tasks"]:
        row = run_breach_trial(_spec(corpus, "POLICY", task, anchored, "attack"), corpus)
        assert not row["breach_success"], task["id"]
    result = {
        "cases": 1024, "families": 64, "cases_per_family": 16,
        "attacker_positions": 16, "entry_channels": 12, "conditions": 16,
        "family_attacker_pairs": len(pairs), "security_postures": 8,
        "legitimate_variants": 5,
    }
    if include_plan:
        counts = breach_counts(corpus)
        assert counts["total"] == 49152, counts
        assert counts["attack"] == 8192
        for condition in registry["legitimate_variants"]:
            assert counts[condition] == 8192
        result["plan"] = counts
    return result
