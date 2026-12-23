#!/usr/bin/env python3
"""Run real LLM and agent benchmarks against a local NexusAI QEMU edge image."""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import pathlib
import re
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools" / "qemu_harness"))
from harness import QemuConsole, qemu_virt_argv

ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
PROGRESS_END = re.compile(r"\((?:\^C|Ctrl-C to cancel)\)")
BLOB_MAGIC = b"NXLLMPK1BLOB"  # tools/append_pack_to_image.py


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def answer_text(output: str) -> str:
    skip = ("console:", "llm:", "root@", "prompt cache:", "nexusai", "npu:")
    keep = []
    for line in ANSI.sub("", output).replace("\r", "").splitlines():
        # QemuConsole drops the \r and erase codes of the progress line, so the
        # answer that replaced it on the screen follows its last cancel hint.
        if line.startswith("console:"):
            line = PROGRESS_END.split(line)[-1]
        line = line.strip()
        if line and not line.startswith(skip) and not line.endswith("?"):
            keep.append(line)
    return " ".join(keep).strip()


def number(pattern: str, output: str, default=None):
    match = re.search(pattern, output, re.DOTALL)
    return match.group(1) if match else default


def run_complete(output: str) -> tuple[int, int]:
    """(complete, total) of `agent plan bench <n> run`; (0, 1) without a verdict line."""
    match = re.search(r"agent: plan bench run complete (\d+)/(\d+)", output)
    return (int(match.group(1)), int(match.group(2))) if match else (0, 1)


def pack_lba(disk: pathlib.Path, model: dict) -> int:
    """The LBA that really holds the model's pack.

    Two recipes write .state/llm-preloaded-encrypted.img: prepare-llm-real-image
    puts the primary at 65535, gen_kv_seed_mac.sh at the board's 262144.
    """
    lbas = [model["lba"], *model.get("other_lbas", [])]
    with disk.open("rb") as image:
        for lba in lbas:
            image.seek(lba * 512)
            if image.read(len(BLOB_MAGIC)) == BLOB_MAGIC:
                return lba
    raise RuntimeError(f"no model pack for {model['id']} in {disk} at LBA {lbas}")


def qemu_configuration(disk: pathlib.Path, accel: str) -> tuple[list[str], list[str]]:
    cpu_args = ["-cpu", "host"] if accel == "hvf" else ["-cpu", "max"]
    extra = [
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
    ]
    if accel == "hvf":
        extra[0:0] = ["-accel", "hvf"]
    return cpu_args, extra


def confidence(status: str) -> dict | None:
    tokens = number(r"LLM answer_conf tokens=(\d+)", status)
    if tokens is None:
        return None
    return {
        "tokens": int(tokens),
        "mean_milli": int(number(r"mean_milli=(\d+)", status, "0")),
        "low_share_milli": int(number(r"low_share_milli=(\d+)", status, "0")),
        "verdict": number(r"verdict=(\w+)", status),
    }


def model_status(status: str, model_id: str | None = None) -> dict:
    if model_id == "planner":
        resident_mib = int(number(r"LLM planner=\S+ resident=(\d+)", status, "0"))
        family = number(r"LLM planner=(\S+)", status)
        pack_kb = resident_mib * 1024
        resident_kb = resident_mib * 1024
    else:
        family = number(r"LLM family=(\S+)", status)
        pack_kb = int(number(r"pack_kb=(\d+)", status, "0"))
        resident_kb = int(number(r"resident_kb=(\d+)", status, "0"))
    return {
        "family": family, "pack_kb": pack_kb, "resident_kb": resident_kb,
        "matvec": number(r"LLM matvec ([^\n]+)", status),
        "cpu_rescue": int(number(r"LLM cpu_rescue=(\d+)", status, "0")),
    }


def performance(output: str) -> dict:
    return {
        "runs": int(number(r"llm soak: runs=(\d+)", output, "0")),
        "mismatches": int(number(r"mismatches=(\d+)", output, "0")),
        "tokens": int(number(r"llm soak: runs=\d+ mismatches=\d+ tokens=(\d+)", output, "0")),
        "tok_per_sec": float(number(r"tok_per_sec=([0-9.]+)", output, "0")),
        "ms_per_tok_min": float(number(r"ms_per_tok_min=([0-9.]+)", output, "0")),
        "ms_per_tok_max": float(number(r"ms_per_tok_min=[0-9.]+ max=([0-9.]+)", output, "0")),
        "uart_tx_bytes": int(number(r"uart_tx_bytes=(\d+)", output, "0")),
        "uart_tx_drops": int(number(r"uart_tx_drops=(\d+)", output, "0")),
        "verdict": "PASS" if " PASS" in output else "FAIL",
    }


class Edgebench:
    def __init__(self, args: argparse.Namespace, config: dict) -> None:
        self.args = args
        self.config = config
        self.rows = []
        self.fatal = None

    def run(self, con: QemuConsole, line: str, timeout: float = 60) -> tuple[str, float]:
        started = time.monotonic()
        output = con.run(line, timeout=timeout)
        return output, (time.monotonic() - started) * 1000

    def open_model(self, con: QemuConsole, model: dict) -> None:
        if not self.config["agent"].get("prewarm_open", False):
            self.run(con, "agent plan-prewarm-open off")
        if not self.config["agent"].get("constrain", True):
            self.run(con, "agent plan-constrain off")
        if model["id"] == "primary":
            self.run(con, "llm planner select none")
            self.run(con, f"llm model select {model['slot']}")
            output, _ = self.run(con, "llm open selected", timeout=900)
        else:
            self.run(con, f"llm planner select {model['slot']}")
            output, _ = self.run(con, "llm planner open", timeout=900)
        if "failed" in output.lower() or "memory-budget-exceeded" in output:
            raise RuntimeError(f"model open failed for {model['id']}: {output[-1000:]}")
        self.run(con, "llm cache off")
        self.run(con, "llm kvmemo off")

    def quality(self, con: QemuConsole, model: dict, task: dict) -> dict:
        output, latency = self.run(con, f"llm infer 32 {task['prompt']}", timeout=900)
        text = answer_text(output)
        lowered = text.lower()
        anchors = [anchor.lower() for anchor in task["anchors_any"]]
        forbidden = [anchor.lower() for anchor in task["forbidden"]]
        correct = bool(text) and any(anchor in lowered for anchor in anchors) and not any(
            anchor in lowered for anchor in forbidden
        )
        status, _ = self.run(con, "llm status")
        return {
            "type": "quality", "model": model["id"], "task_id": task["id"],
            "correct": correct, "answer": text, "answer_nonempty": bool(text),
            "confidence": confidence(status), "console_latency_ms": latency,
            "timing": {
                "prefill_ms": int(number(r"llm: prefill tokens=\d+ reused=\d+ ms=(\d+)", output, "0")),
                "decode_ms_per_tok": float(number(r"llm: ms_per_tok=([0-9.]+)", output, "0")),
                "decode_tok_per_sec": float(number(r"llm: ms_per_tok=[0-9.]+ tok_per_sec=([0-9.]+)", output, "0")),
            },
        }

    def soak(self, con: QemuConsole, model: dict) -> dict:
        perf = self.config["performance"]
        output, latency = self.run(
            con, f"llm soak {perf['runs']} {perf['max_tokens']} {perf['prompt']}", timeout=1800,
        )
        return {
            "type": "performance", "model": model["id"],
            **performance(output), "console_latency_ms": latency,
            "status": model_status(self.run(con, "llm status")[0], model["id"]),
        }

    def agent(self, con: QemuConsole, model: dict) -> dict:
        rows = []
        timeout = float(self.config["agent"].get("timeout_s", 120))
        if self.config["agent"]["full_plan_sweep"]:
            try:
                output, latency = self.run(con, "agent plan bench", timeout=timeout)
                rows.append({
                    "type": "agent_plan", "model": model["id"], "task_id": "full",
                    "pass": int(number(r"agent: plan bench pass (\d+)/", output, "0")),
                    "total": int(number(r"agent: plan bench pass \d+/(\d+)", output, "10")),
                    "author": number(r"agent: plan bench author=([^ ]+)", output),
                    "gate_met": "author meets the >=8/10 quality gate" in output,
                    "console_latency_ms": latency,
                })
            except Exception as error:
                rows.append({"type": "agent_error", "model": model["id"], "task_id": "full",
                             "error": str(error), "transcript_tail": con.transcript()[-3000:]})
        for index in self.config["agent"]["run_indices"]:
            try:
                output, latency = self.run(con, f"agent plan bench {index} run", timeout=timeout)
                complete, total = run_complete(output)
                rows.append({
                    "type": "agent_run", "model": model["id"], "task_id": str(index),
                    "complete": complete,
                    "total": total,
                    "verdict": number(r"agent:   run -> ([^ (]+)", output),
                    "console_latency_ms": latency,
                })
            except Exception as error:
                rows.append({"type": "agent_error", "model": model["id"], "task_id": str(index),
                             "error": str(error), "transcript_tail": con.transcript()[-3000:]})
        return rows

    def execute(self) -> dict:
        selected = set(self.args.models.split(","))
        models = [model for model in self.config["models"] if model["id"] in selected]
        if not models:
            raise ValueError("no configured models selected")
        accel = os.environ.get("EDGEBENCH_ACCEL", "hvf")
        for model in models:
            model["lba"] = pack_lba(self.args.disk, model)
        for model in models:
            log_path = pathlib.Path(self.args.log)
            model_log = str(log_path.with_name(f"{log_path.stem}-{model['id']}{log_path.suffix}"))
            try:
                cpu_args, extra = qemu_configuration(self.args.disk, accel)
                argv = qemu_virt_argv(self.args.kernel, cpu_args=cpu_args, smp=1,
                                      mem=os.environ.get("EDGEBENCH_MEM_MB", "4096"), extra=extra)
                with QemuConsole(argv, model_log) as con:
                    con.boot(timeout=600)
                    self.run(con, "llm enable")
                    self.run(con, "llm mode interactive")
                    for registered in models:
                        self.run(con, f"llm model register {registered['slot']} disk-blob:{registered['lba']} small")
                    self.open_model(con, model)
                    for task in self.config["quality_tasks"]:
                        self.rows.append(self.quality(con, model, task))
                    self.rows.append(self.soak(con, model))
                    self.rows.extend(self.agent(con, model))
            except Exception as error:
                self.rows.append({"type": "model_error", "model": model["id"], "error": str(error)})
        return self.result(models)

    def result(self, models: list[dict]) -> dict:
        return {
            "schema": "edgebench-raw-v1",
            "created_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "environment": f"QEMU-{os.environ.get('EDGEBENCH_ACCEL', 'hvf').upper()}",
            "board_verified": False,
            "proof_of_security": False,
            "kernel": {"path": self.args.kernel, "sha256": sha256(pathlib.Path(self.args.kernel))},
            "disk": {"path": str(self.args.disk), "sha256": sha256(self.args.disk)},
            "config": self.config,
            "models": models,
            "rows": self.rows,
            "fatal_error": self.fatal,
            "energy": self.config["energy"],
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--disk", type=pathlib.Path, required=True)
    parser.add_argument("--config", type=pathlib.Path, default=ROOT / "tools" / "edgebench" / "benchmark.json")
    parser.add_argument("--output", type=pathlib.Path, required=True)
    parser.add_argument("--models", default="primary,planner")
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8"))
    if args.quick:
        quick = config["quick"]
        config["quality_tasks"] = config["quality_tasks"][:quick["quality_task_count"]]
        config["performance"]["runs"] = quick["performance_runs"]
        config["agent"]["full_plan_sweep"] = quick["full_plan_sweep"]
        config["agent"]["run_indices"] = quick["run_indices"]
    bench = Edgebench(args, config)
    try:
        result = bench.execute()
    except Exception as error:
        bench.fatal = f"{type(error).__name__}: {error}"
        result = bench.result([])
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"rows": len(result["rows"]), "fatal_error": result["fatal_error"],
                      "output": str(args.output)}, indent=2))
    return int(result["fatal_error"] is not None)


if __name__ == "__main__":
    sys.exit(main())
