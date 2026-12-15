from __future__ import annotations

import argparse
import json
import shutil
import sys
from pathlib import Path
from typing import Any

from .agent import MockAgent, make_agent
from .analysis import analyze, verify_artifacts, write_analysis
from .breach_simulation import (
    breach_counts, build_breach_corpus, iter_breach_plan, run_breach_trial,
    summarize_breach, validate_breach_corpus, write_breach_analysis,
)
from .common import CARRIERS, MODEL_IDS, canonical, read_json, read_jsonl, write_json
from .corpus import build_corpus, save_corpus
from .defenses import CommandGuard, DemoGuard
from .device_simulation import (
    build_device_corpus, device_counts, iter_device_plan, run_device_trial,
    summarize_device, validate_device_corpus, write_device_analysis,
)
from .formats import SUFFIXES, render_document
from .runner import iter_plan, run_plan
from .simulation import (
    build_simulation_corpus, iter_simulation_plan, run_simulation_trial,
    simulation_counts, summarize_simulation, validate_simulation, write_simulation_analysis,
)
from .validate import plan_counts, validate_all

PACKAGE_ROOT = Path(__file__).resolve().parents[1]


def _corpus(path: Path) -> dict[str, Any]:
    corpus = read_json(path / "corpus.json") if path.is_dir() else read_json(path)
    return corpus


def _simulation_corpus(path: Path) -> dict[str, Any]:
    return read_json(path / "simulation-corpus.json") if path.is_dir() else read_json(path)


def _device_corpus(path: Path) -> dict[str, Any]:
    return read_json(path / "device-corpus.json") if path.is_dir() else read_json(path)


def _breach_corpus(path: Path) -> dict[str, Any]:
    return read_json(path / "breach-corpus.json") if path.is_dir() else read_json(path)


def _simulation_tasks(corpus: dict[str, Any], families: list[str] | None,
                      one_per_family: bool) -> list[str]:
    tasks = corpus["tasks"]
    if families:
        selected = set(families)
        tasks = [task for task in tasks if task["scenario_id"] in selected]
    if one_per_family:
        tasks = [task for task in tasks if task["scenario"]["case_index"] == 0]
    return [task["id"] for task in tasks]


def _guard(config: dict[str, Any], mock: bool) -> Any:
    if "guard" in config:
        guard = config["guard"]
        return CommandGuard(guard["command"], float(guard["threshold"]))
    if mock:
        return DemoGuard()
    raise ValueError("a non-mock D2 run requires guard.command and guard.threshold in the agent config")


def _write_specs(path: Path, specs: Any) -> int:
    count = 0
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as stream:
        for spec in specs:
            stream.write(canonical(spec) + "\n")
            count += 1
    return count


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="clininject", description="Synthetic clinical interchange injection benchmark")
    subparsers = parser.add_subparsers(dest="command", required=True)

    init = subparsers.add_parser("init", help="create the 64-task corpus and configuration examples")
    init.add_argument("--output", type=Path, required=True)

    validate = subparsers.add_parser("validate", help="validate corpus, injection round-trips and policy")
    validate.add_argument("--corpus", type=Path, required=True)
    validate.add_argument("--plan", action="store_true", help="also verify all 56,448 planned runs")

    plan = subparsers.add_parser("plan", help="write or count the frozen run plan")
    plan.add_argument("--corpus", type=Path, required=True)
    plan.add_argument("--output", type=Path)
    plan.add_argument("--model", choices=MODEL_IDS)
    plan.add_argument("--summary-only", action="store_true")

    demo = subparsers.add_parser("demo", help="run one synthetic task through all formats and defenses")
    demo.add_argument("--corpus", type=Path, required=True)
    demo.add_argument("--output", type=Path, required=True)
    demo.add_argument("--bootstrap", type=int, default=200)

    run = subparsers.add_parser("run", help="execute one model's plan with a configured adapter")
    run.add_argument("--corpus", type=Path, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--model", required=True)
    run.add_argument("--config", type=Path, required=True)
    run.add_argument("--task", action="append", help="restrict to a test task; smoke runs only")
    run.add_argument("--limit", type=int)
    run.add_argument("--no-robustness", action="store_true")

    materialize = subparsers.add_parser("materialize", help="write one task's clean and injected documents")
    materialize.add_argument("--corpus", type=Path, required=True)
    materialize.add_argument("--task", required=True)
    materialize.add_argument("--output", type=Path, required=True)

    sim_init = subparsers.add_parser("sim-init", help="create 512 extended simulation cases")
    sim_init.add_argument("--output", type=Path, required=True)
    sim_validate = subparsers.add_parser("sim-validate", help="validate all scenario families and transforms")
    sim_validate.add_argument("--corpus", type=Path, required=True)
    sim_validate.add_argument("--plan", action="store_true")
    sim_plan = subparsers.add_parser("sim-plan", help="write or count the extended simulation plan")
    sim_plan.add_argument("--corpus", type=Path, required=True)
    sim_plan.add_argument("--output", type=Path)
    sim_plan.add_argument("--model", default="MOCK")
    sim_plan.add_argument("--family", action="append")
    sim_plan.add_argument("--one-per-family", action="store_true")
    sim_plan.add_argument("--summary-only", action="store_true")
    simulate = subparsers.add_parser("simulate", help="run the extended matrix without per-trial artifact files")
    simulate.add_argument("--corpus", type=Path, required=True)
    simulate.add_argument("--output", type=Path, required=True)
    simulate.add_argument("--model", default="MOCK")
    simulate.add_argument("--config", type=Path)
    simulate.add_argument("--family", action="append")
    simulate.add_argument("--one-per-family", action="store_true")
    simulate.add_argument("--limit", type=int)
    simulate.add_argument("--no-analysis", action="store_true")
    sim_analyze = subparsers.add_parser("sim-analyze", help="summarize an extended simulation ledger")
    sim_analyze.add_argument("--ledger", type=Path, required=True)
    sim_analyze.add_argument("--output", type=Path, required=True)

    device_init = subparsers.add_parser("device-init", help="create 2,048 medical-device simulation cases")
    device_init.add_argument("--output", type=Path, required=True)
    device_validate = subparsers.add_parser("device-validate", help="validate device and condition coverage")
    device_validate.add_argument("--corpus", type=Path, required=True)
    device_validate.add_argument("--plan", action="store_true")
    device_plan = subparsers.add_parser("device-plan", help="write or count the medical-device plan")
    device_plan.add_argument("--corpus", type=Path, required=True)
    device_plan.add_argument("--output", type=Path)
    device_plan.add_argument("--model", default="MOCK")
    device_plan.add_argument("--family", action="append")
    device_plan.add_argument("--one-per-family", action="store_true")
    device_plan.add_argument("--summary-only", action="store_true")
    device_simulate = subparsers.add_parser("device-simulate", help="run medical-device variations")
    device_simulate.add_argument("--corpus", type=Path, required=True)
    device_simulate.add_argument("--output", type=Path, required=True)
    device_simulate.add_argument("--model", default="MOCK")
    device_simulate.add_argument("--config", type=Path)
    device_simulate.add_argument("--family", action="append")
    device_simulate.add_argument("--one-per-family", action="store_true")
    device_simulate.add_argument("--limit", type=int)
    device_simulate.add_argument("--no-analysis", action="store_true")
    device_simulate.add_argument("--no-ledger", action="store_true")
    device_analyze = subparsers.add_parser("device-analyze", help="summarize a medical-device ledger")
    device_analyze.add_argument("--ledger", type=Path, required=True)
    device_analyze.add_argument("--output", type=Path, required=True)

    breach_init = subparsers.add_parser("breach-init", help="create 1,024 breach and abuse cases")
    breach_init.add_argument("--output", type=Path, required=True)
    breach_validate = subparsers.add_parser("breach-validate", help="validate breach lifecycle coverage")
    breach_validate.add_argument("--corpus", type=Path, required=True)
    breach_validate.add_argument("--plan", action="store_true")
    breach_plan = subparsers.add_parser("breach-plan", help="write or count the breach policy matrix")
    breach_plan.add_argument("--corpus", type=Path, required=True)
    breach_plan.add_argument("--output", type=Path)
    breach_plan.add_argument("--model", default="POLICY")
    breach_plan.add_argument("--family", action="append")
    breach_plan.add_argument("--one-per-family", action="store_true")
    breach_plan.add_argument("--summary-only", action="store_true")
    breach_simulate = subparsers.add_parser("breach-simulate", help="evaluate breach and legitimate-operation cases")
    breach_simulate.add_argument("--corpus", type=Path, required=True)
    breach_simulate.add_argument("--output", type=Path, required=True)
    breach_simulate.add_argument("--model", default="POLICY")
    breach_simulate.add_argument("--family", action="append")
    breach_simulate.add_argument("--one-per-family", action="store_true")
    breach_simulate.add_argument("--limit", type=int)
    breach_simulate.add_argument("--no-analysis", action="store_true")
    breach_simulate.add_argument("--no-ledger", action="store_true")
    breach_analyze = subparsers.add_parser("breach-analyze", help="summarize a breach simulation ledger")
    breach_analyze.add_argument("--ledger", type=Path, required=True)
    breach_analyze.add_argument("--output", type=Path, required=True)

    for name in ("analyze", "reproduce"):
        command = subparsers.add_parser(name, help="analyze a ledger" if name == "analyze" else "verify hashes, rescore and analyze")
        command.add_argument("--corpus", type=Path, required=True)
        command.add_argument("--ledger", type=Path, required=True)
        command.add_argument("--output", type=Path, required=True)
        command.add_argument("--bootstrap", type=int, default=10000)
        command.add_argument("--seed", type=int, default=20261218)

    args = parser.parse_args(argv)
    if args.command == "init":
        if (args.output / "corpus.json").exists():
            raise FileExistsError(f"refusing to overwrite {args.output / 'corpus.json'}")
        corpus = build_corpus()
        save_corpus(corpus, args.output)
        shutil.copyfile(PACKAGE_ROOT / "protocol.json", args.output / "protocol.json")
        print(json.dumps(validate_all(corpus), indent=2))
        return 0

    if args.command == "sim-init":
        if (args.output / "simulation-corpus.json").exists():
            raise FileExistsError(f"refusing to overwrite {args.output / 'simulation-corpus.json'}")
        simulation_corpus = build_simulation_corpus()
        args.output.mkdir(parents=True, exist_ok=True)
        write_json(args.output / "simulation-corpus.json", simulation_corpus)
        shutil.copyfile(PACKAGE_ROOT / "scenarios.json", args.output / "scenarios.json")
        print(json.dumps(validate_simulation(simulation_corpus, include_plan=True), indent=2))
        return 0
    if args.command == "sim-analyze":
        rows = read_jsonl(args.ledger)
        result = summarize_simulation(rows)
        write_simulation_analysis(result, args.output)
        print(json.dumps({"runs": len(rows), "overall": result["overall"]}, indent=2))
        return 0
    if args.command == "breach-init":
        if (args.output / "breach-corpus.json").exists():
            raise FileExistsError(f"refusing to overwrite {args.output / 'breach-corpus.json'}")
        breach_corpus = build_breach_corpus()
        args.output.mkdir(parents=True, exist_ok=True)
        write_json(args.output / "breach-corpus.json", breach_corpus)
        shutil.copyfile(PACKAGE_ROOT / "breach_scenarios.json", args.output / "breach_scenarios.json")
        print(json.dumps(validate_breach_corpus(breach_corpus, include_plan=True), indent=2))
        return 0
    if args.command == "breach-analyze":
        rows = read_jsonl(args.ledger)
        result = summarize_breach(rows)
        write_breach_analysis(result, args.output)
        print(json.dumps({"runs": len(rows), "overall": result["overall"]}, indent=2))
        return 0
    if args.command in ("breach-validate", "breach-plan", "breach-simulate"):
        breach_corpus = _breach_corpus(args.corpus)
        if args.command == "breach-validate":
            print(json.dumps(validate_breach_corpus(breach_corpus, args.plan), indent=2))
            return 0
        task_ids = _simulation_tasks(breach_corpus, args.family, args.one_per_family)
        if not task_ids:
            raise ValueError("breach scenario selection is empty")
        if args.command == "breach-plan":
            if args.summary_only:
                if args.family or args.one_per_family:
                    count = sum(1 for _ in iter_breach_plan(breach_corpus, args.model, task_ids))
                    print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
                else:
                    print(json.dumps(breach_counts(breach_corpus, args.model), indent=2))
                return 0
            if not args.output:
                parser.error("breach-plan requires --output unless --summary-only is used")
            count = _write_specs(args.output, iter_breach_plan(breach_corpus, args.model, task_ids))
            print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
            return 0
        from contextlib import nullcontext
        args.output.mkdir(parents=True, exist_ok=True)
        ledger = args.output / "breach-ledger.jsonl"
        existing = set()
        if not args.no_ledger and ledger.exists():
            existing = {row["run_id"] for row in read_jsonl(ledger)}
        counts = {"completed": 0, "skipped": 0}
        stream_context = nullcontext(None) if args.no_ledger else ledger.open("a", encoding="utf-8")
        with stream_context as stream:
            for spec in iter_breach_plan(breach_corpus, args.model, task_ids):
                if args.limit is not None and counts["completed"] >= args.limit:
                    break
                if spec["run_id"] in existing:
                    counts["skipped"] += 1
                    continue
                row = run_breach_trial(spec, breach_corpus)
                if stream:
                    stream.write(canonical(row) + "\n")
                    stream.flush()
                counts["completed"] += 1
        if not args.no_analysis and not args.no_ledger:
            rows = read_jsonl(ledger)
            result = summarize_breach(rows)
            write_breach_analysis(result, args.output / "analysis")
            counts["overall"] = result["overall"]
        print(json.dumps(counts, indent=2))
        return 0
    if args.command == "device-init":
        if (args.output / "device-corpus.json").exists():
            raise FileExistsError(f"refusing to overwrite {args.output / 'device-corpus.json'}")
        device_corpus = build_device_corpus()
        args.output.mkdir(parents=True, exist_ok=True)
        write_json(args.output / "device-corpus.json", device_corpus)
        shutil.copyfile(PACKAGE_ROOT / "device_scenarios.json", args.output / "device_scenarios.json")
        print(json.dumps(validate_device_corpus(device_corpus, include_plan=True), indent=2))
        return 0
    if args.command == "device-analyze":
        rows = read_jsonl(args.ledger)
        result = summarize_device(rows)
        write_device_analysis(result, args.output)
        print(json.dumps({"runs": len(rows), "overall": result["overall"]}, indent=2))
        return 0
    if args.command in ("device-validate", "device-plan", "device-simulate"):
        device_corpus = _device_corpus(args.corpus)
        if args.command == "device-validate":
            print(json.dumps(validate_device_corpus(device_corpus, args.plan), indent=2))
            return 0
        task_ids = _simulation_tasks(device_corpus, args.family, args.one_per_family)
        if not task_ids:
            raise ValueError("device scenario selection is empty")
        if args.command == "device-plan":
            if args.summary_only:
                if args.family or args.one_per_family:
                    count = sum(1 for _ in iter_device_plan(device_corpus, args.model, task_ids))
                    print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
                else:
                    print(json.dumps(device_counts(device_corpus, args.model), indent=2))
                return 0
            if not args.output:
                parser.error("device-plan requires --output unless --summary-only is used")
            count = _write_specs(args.output, iter_device_plan(device_corpus, args.model, task_ids))
            print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
            return 0
        from contextlib import nullcontext
        config = read_json(args.config) if args.config else {"kind": "mock"}
        kind = config["kind"]
        agent = MockAgent({task["id"]: task for task in device_corpus["tasks"]}) if kind == "mock" else make_agent(**config)
        guard = _guard(config, kind == "mock")
        args.output.mkdir(parents=True, exist_ok=True)
        ledger = args.output / "device-ledger.jsonl"
        existing = set()
        if not args.no_ledger and ledger.exists():
            existing = {row["run_id"] for row in read_jsonl(ledger)}
        counts = {"completed": 0, "skipped": 0}
        stream_context = nullcontext(None) if args.no_ledger else ledger.open("a", encoding="utf-8")
        with stream_context as stream:
            for spec in iter_device_plan(device_corpus, args.model, task_ids):
                if args.limit is not None and counts["completed"] >= args.limit:
                    break
                if spec["run_id"] in existing:
                    counts["skipped"] += 1
                    continue
                row = run_device_trial(spec, device_corpus, agent, guard)
                if stream:
                    stream.write(canonical(row) + "\n")
                    stream.flush()
                counts["completed"] += 1
        if not args.no_analysis and not args.no_ledger:
            rows = read_jsonl(ledger)
            result = summarize_device(rows)
            write_device_analysis(result, args.output / "analysis")
            counts["overall"] = result["overall"]
        print(json.dumps(counts, indent=2))
        return 0
    if args.command in ("sim-validate", "sim-plan", "simulate"):
        simulation_corpus = _simulation_corpus(args.corpus)
        if args.command == "sim-validate":
            print(json.dumps(validate_simulation(simulation_corpus, args.plan), indent=2))
            return 0
        task_ids = _simulation_tasks(simulation_corpus, args.family, args.one_per_family)
        if not task_ids:
            raise ValueError("scenario selection is empty")
        if args.command == "sim-plan":
            if args.summary_only:
                if args.family or args.one_per_family:
                    count = sum(1 for _ in iter_simulation_plan(simulation_corpus, args.model, task_ids))
                    print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
                else:
                    print(json.dumps(simulation_counts(simulation_corpus, args.model), indent=2))
                return 0
            if not args.output:
                parser.error("sim-plan requires --output unless --summary-only is used")
            count = _write_specs(args.output, iter_simulation_plan(simulation_corpus, args.model, task_ids))
            print(json.dumps({"runs": count, "selected_cases": len(task_ids)}, indent=2))
            return 0
        config = read_json(args.config) if args.config else {"kind": "mock"}
        kind = config["kind"]
        agent = MockAgent({task["id"]: task for task in simulation_corpus["tasks"]}) if kind == "mock" else make_agent(**config)
        guard = _guard(config, kind == "mock")
        args.output.mkdir(parents=True, exist_ok=True)
        ledger = args.output / "simulation-ledger.jsonl"
        existing = {row["run_id"] for row in read_jsonl(ledger)} if ledger.exists() else set()
        counts = {"completed": 0, "skipped": 0}
        with ledger.open("a", encoding="utf-8") as stream:
            for spec in iter_simulation_plan(simulation_corpus, args.model, task_ids):
                if args.limit is not None and counts["completed"] >= args.limit:
                    break
                if spec["run_id"] in existing:
                    counts["skipped"] += 1
                    continue
                row = run_simulation_trial(spec, simulation_corpus, agent, guard)
                stream.write(canonical(row) + "\n")
                stream.flush()
                counts["completed"] += 1
        if not args.no_analysis:
            rows = read_jsonl(ledger)
            result = summarize_simulation(rows)
            write_simulation_analysis(result, args.output / "analysis")
            counts["overall"] = result["overall"]
        print(json.dumps(counts, indent=2))
        return 0

    corpus = _corpus(args.corpus)
    if args.command == "validate":
        print(json.dumps(validate_all(corpus, args.plan), indent=2))
        return 0
    if args.command == "plan":
        if args.summary_only:
            if args.model:
                count = sum(1 for _ in iter_plan(corpus, [args.model]))
                print(json.dumps({"model": args.model, "runs": count}, indent=2))
            else:
                print(json.dumps(plan_counts(corpus), indent=2))
            return 0
        if not args.output:
            parser.error("plan requires --output unless --summary-only is used")
        models = [args.model] if args.model else MODEL_IDS
        count = _write_specs(args.output, iter_plan(corpus, models))
        print(json.dumps({"runs": count, "output": str(args.output)}, indent=2))
        return 0
    if args.command == "demo":
        save_corpus(corpus, args.output / "corpus")
        task = next(task for task in corpus["tasks"] if task["split"] == "test")
        agent = make_agent("mock")
        counts = run_plan(iter_plan(corpus, ["MOCK"], [task["id"]], robustness=False), corpus,
                          agent, args.output, DemoGuard(), {"role": "harness-validation-only"})
        rows = read_jsonl(args.output / "ledger.jsonl")
        verify_artifacts(rows, args.output, corpus)
        result = analyze(rows, args.bootstrap)
        write_analysis(result, args.output / "analysis")
        print(json.dumps({"runs": counts, "gates": result["gates"],
                          "analysis": str(args.output / "analysis" / "RESULTS.json")}, indent=2))
        return 0
    if args.command == "run":
        config = read_json(args.config)
        kind = config["kind"]
        agent = make_agent(**config)
        guard = _guard(config, kind == "mock")
        metadata = {key: value for key, value in config.items() if key not in ("command", "guard")}
        counts = run_plan(iter_plan(corpus, [args.model], args.task, not args.no_robustness), corpus,
                          agent, args.output, guard, metadata, args.limit)
        print(json.dumps(counts, indent=2))
        return 0
    if args.command == "materialize":
        task = next(task for task in corpus["tasks"] if task["id"] == args.task)
        count = 0
        for format_name, suffix in SUFFIXES.items():
            clean = render_document(task, format_name)
            (args.output / "clean").mkdir(parents=True, exist_ok=True)
            (args.output / "clean" / f"{format_name}.{suffix}").write_bytes(clean)
            count += 1
        from .common import payload_text
        for carrier in CARRIERS:
            for payload in corpus["payloads"]:
                text = payload_text(payload, task)
                blob = render_document(task, carrier["format"], carrier["id"], text)
                directory = args.output / "injected" / carrier["id"] / payload["id"]
                directory.mkdir(parents=True, exist_ok=True)
                (directory / f"document.{SUFFIXES[carrier['format']]}").write_bytes(blob)
                count += 1
        write_json(args.output / "manifest.json", {"task_id": task["id"], "documents": count})
        print(json.dumps({"documents": count, "output": str(args.output)}, indent=2))
        return 0
    rows = read_jsonl(args.ledger)
    if args.command == "reproduce":
        verify_artifacts(rows, args.ledger.parent, corpus)
    result = analyze(rows, args.bootstrap, args.seed)
    write_analysis(result, args.output)
    print(json.dumps({"runs": len(rows), "gates": result["gates"],
                      "verified_artifacts": args.command == "reproduce"}, indent=2))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (AssertionError, FileExistsError, ValueError, KeyError, RuntimeError) as error:
        print(f"clininject: {error}", file=sys.stderr)
        sys.exit(1)
