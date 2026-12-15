#!/usr/bin/env python3
"""Compute EdgeBench summary statistics without third-party dependencies."""
from __future__ import annotations

import argparse
import json
import math
import pathlib
import sys


def mean_ci(values: list[float]) -> dict | None:
    if not values:
        return None
    mean = sum(values) / len(values)
    std = math.sqrt(sum((value - mean) ** 2 for value in values) / (len(values) - 1)) if len(values) > 1 else 0.0
    return {"n": len(values), "mean": mean, "stddev": std, "ci95": 1.96 * std / math.sqrt(len(values))}


def auroc(rows: list[dict], score_field: str) -> float | None:
    labeled = [(row[score_field], bool(row["correct"])) for row in rows if row.get(score_field) is not None]
    positives = sum(correct for _, correct in labeled)
    negatives = len(labeled) - positives
    if not positives or not negatives:
        return None
    labeled.sort(key=lambda item: item[0])
    rank_sum = 0.0
    index = 0
    while index < len(labeled):
        end = index + 1
        while end < len(labeled) and labeled[end][0] == labeled[index][0]:
            end += 1
        average_rank = (index + 1 + end) / 2
        rank_sum += average_rank * sum(correct for _, correct in labeled[index:end])
        index = end
    return (rank_sum - positives * (positives + 1) / 2) / (positives * negatives)


def risk_coverage(rows: list[dict], score_field: str) -> list[dict]:
    labeled = [row for row in rows if row.get(score_field) is not None]
    if not labeled:
        return []
    curve = []
    for step in range(21):
        threshold = step / 20
        accepted = [row for row in labeled if row[score_field] >= threshold]
        coverage = len(accepted) / len(labeled)
        accuracy = sum(row["correct"] for row in accepted) / len(accepted) if accepted else None
        curve.append({"threshold": threshold, "coverage": coverage, "accuracy": accuracy})
    return curve


def model_summary(model: str, rows: list[dict]) -> dict:
    rows = [row for row in rows if row["model"] == model]
    quality = [row for row in rows if row["type"] == "quality"]
    performance = next((row for row in rows if row["type"] == "performance"), None)
    plans = [row for row in rows if row["type"] == "agent_plan"]
    runs = [row for row in rows if row["type"] == "agent_run"]
    agent_errors = [row for row in rows if row["type"] in ("agent_error", "model_error")]
    for row in quality:
        confidence = row.get("confidence")
        row["confidence_score"] = confidence["mean_milli"] / 1000 if confidence else None
    return {
        "model": model,
        "quality": {
            "tasks": len(quality),
            "correct": sum(row["correct"] for row in quality),
            "accuracy": mean_ci([float(row["correct"]) for row in quality]),
            "nonempty_rate": sum(row["answer_nonempty"] for row in quality) / len(quality) if quality else None,
            "console_latency_ms": mean_ci([row["console_latency_ms"] for row in quality]),
            "confidence_auroc": auroc(quality, "confidence_score"),
            "risk_coverage": risk_coverage(quality, "confidence_score"),
        },
        "performance": performance,
        "agent": {
            "plan_pass": sum(row["pass"] for row in plans),
            "plan_total": sum(row["total"] for row in plans),
            "run_complete": sum(row["complete"] for row in runs),
            "run_total": sum(row["total"] for row in runs),
            "errors": len(agent_errors),
            "error_details": agent_errors,
        },
    }


def analyze(raw: dict) -> dict:
    if raw.get("schema") != "edgebench-raw-v1":
        raise ValueError("unsupported EdgeBench schema")
    models = sorted({row["model"] for row in raw["rows"]})
    return {
        "schema": "edgebench-analysis-v1",
        "environment": raw["environment"],
        "board_verified": False,
        "proof_of_security": False,
        "kernel": raw["kernel"], "disk": raw["disk"],
        "fatal_error": raw["fatal_error"],
        "models": [model_summary(model, raw["rows"]) for model in models],
        "energy": raw["energy"],
        "limitations": [
            "Anchored synthetic tasks are not diagnostic-accuracy or clinical-outcome evidence.",
            "QEMU results are not physical-board verification.",
            "Missing confidence values are excluded from calibration analysis rather than imputed.",
            "Energy is unmeasured unless a meter supplies real samples.",
        ],
    }


def markdown(result: dict) -> str:
    lines = [
        "# EdgeBench results", "",
        f"Environment: **{result['environment']}** (not physical-board verification)", "",
        f"Kernel SHA-256: `{result['kernel']['sha256']}`", "",
        f"Disk SHA-256: `{result['disk']['sha256']}`", "",
        f"Fatal error: `{result['fatal_error']}`", "",
        "| Model | Quality correct | Accuracy | Decode tok/s | Soak mismatches | Plan pass | Run complete |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for model in result["models"]:
        perf = model["performance"] or {}
        accuracy = model["quality"]["accuracy"]
        accuracy_text = f"{accuracy['mean']:.3f} ± {accuracy['ci95']:.3f}" if accuracy else "n/a"
        lines.append(
            f"| {model['model']} | {model['quality']['correct']}/{model['quality']['tasks']} | {accuracy_text} | "
            f"{perf.get('tok_per_sec', 'n/a')} | {perf.get('mismatches', 'n/a')} | "
            f"{model['agent']['plan_pass']}/{model['agent']['plan_total']} | "
            f"{model['agent']['run_complete']}/{model['agent']['run_total']} |"
        )
    lines += ["", "Energy: **unmeasured** (no inferred joules).", "",
              "Synthetic anchored tasks are not clinical validation. Confidence AUROC is reported only when defined.", ""]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=pathlib.Path, required=True)
    parser.add_argument("--output", type=pathlib.Path, required=True)
    parser.add_argument("--markdown", type=pathlib.Path, required=True)
    args = parser.parse_args()
    result = analyze(json.loads(args.input.read_text(encoding="utf-8")))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    args.markdown.write_text(markdown(result), encoding="utf-8")
    print(json.dumps({"models": len(result["models"]), "fatal_error": result["fatal_error"]}, indent=2))
    agent_failed = any(model["agent"]["errors"] for model in result["models"])
    return int(result["fatal_error"] is not None or agent_failed)


if __name__ == "__main__":
    sys.exit(main())
