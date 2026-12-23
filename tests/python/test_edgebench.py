"""Host tests for EdgeBench metrics and real-run evidence handling."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools" / "edgebench"))
sys.path.insert(0, str(ROOT / "tools" / "qemu_harness"))

import analyze
import qemu_edgebench as edge


def metric_tests() -> None:
    assert analyze.mean_ci([1.0, 2.0, 3.0])["mean"] == 2.0
    rows = [
        {"correct": True, "score": 0.9}, {"correct": True, "score": 0.8},
        {"correct": False, "score": 0.4}, {"correct": False, "score": 0.2},
    ]
    assert analyze.auroc(rows, "score") == 1.0
    curve = analyze.risk_coverage(rows, "score")
    assert curve[0]["coverage"] == 1.0 and curve[15]["coverage"] == 0.5
    assert curve[15]["accuracy"] == 1.0
    assert analyze.auroc([{"correct": True, "score": 0.5}], "score") is None


def parser_tests() -> None:
    soak = (
        "llm soak: runs=3 mismatches=0 tokens=96 tok_per_sec=12.50 "
        "ms_per_tok_min=70.0 max=90.0 uart_tx_bytes=1000 uart_tx_drops=0 PASS"
    )
    perf = edge.performance(soak)
    assert perf["runs"] == 3 and perf["mismatches"] == 0
    assert perf["tokens"] == 96 and perf["tok_per_sec"] == 12.5
    assert perf["ms_per_tok_max"] == 90.0
    status = (
        "LLM answer_conf tokens=12 mean_milli=733 low_share_milli=80 verdict=ok\n"
        "LLM family=qwen25-1.5b pack_kb=100000 resident_kb=90000\n"
        "LLM matvec npu=4 par_sdot=2 sdot=3 scalar=0\nLLM cpu_rescue=0"
    )
    assert edge.confidence(status)["mean_milli"] == 733
    model = edge.model_status(status)
    assert model["pack_kb"] == 100000 and model["resident_kb"] == 90000
    assert model["cpu_rescue"] == 0
    planner_status = "LLM family=qwen25-1.5b pack_kb=100000 resident_kb=90000\nLLM planner=qwen25-0.5b resident=380/380 MB"
    planner = edge.model_status(planner_status, "planner")
    assert planner["family"] == "qwen25-0.5b"
    assert planner["pack_kb"] == planner["resident_kb"] == 380 * 1024
    assert edge.answer_text("console: working\nParis is the capital.\nllm: done") == "Paris is the capital."
    # As QemuConsole.run returns it: \r and escape codes already dropped.
    for progress in ("prefill 5/15 tok    [>=<   ]  (^C)",
                     "prefill 1/15 tok    [>=<   ]  (^C)console: waiting for local llm"
                     "    [ >=<  ]  (Ctrl-C to cancel)"):
        assert edge.answer_text(
            f"llm: streaming\n\nconsole: waiting for local llm - {progress}"
            "DNA stands for Deoxyribonucleic acid.\n\nllm: prefill tokens=10\n"
        ) == "DNA stands for Deoxyribonucleic acid."
    assert edge.answer_text("console: waiting for local llm [>=<   ]  (^C)\nllm: done") == ""
    cpu_args, extra = edge.qemu_configuration(pathlib.Path("model.img"), "hvf")
    assert cpu_args == ["-cpu", "host"]
    assert extra[:2] == ["-accel", "hvf"]
    assert "snapshot=on" in extra[-1]


def agent_run_tests() -> None:
    line = "agent: plan bench run complete 1/2 not-planned 0 aborted 0"
    assert edge.run_complete(line) == (1, 2)
    assert edge.run_complete("no verdict") == (0, 1)

    class Bench(edge.Edgebench):
        def run(self, con, line, timeout=60):
            return "agent:   run -> ran (steps ok 2)\nagent: plan bench run complete 1/1 x", 5.0

    config = {"agent": {"full_plan_sweep": False, "run_indices": [3]}}
    rows = Bench(None, config).agent(None, {"id": "planner"})
    assert [(row["type"], row["complete"], row["total"], row["verdict"]) for row in rows] == [
        ("agent_run", 1, 1, "ran")
    ]


def pack_location_tests() -> None:
    model = {"id": "primary", "lba": 8, "other_lbas": [32]}
    with tempfile.TemporaryDirectory() as folder:
        disk = pathlib.Path(folder) / "disk.img"
        for lba in (8, 32):
            image = bytearray(64 * 512)
            image[lba * 512:lba * 512 + 12] = b"NXLLMPK1BLOB"
            disk.write_bytes(image)
            assert edge.pack_lba(disk, model) == lba
        disk.write_bytes(bytes(64 * 512))
        try:
            edge.pack_lba(disk, model)
        except RuntimeError as error:
            assert "no model pack for primary" in str(error)
        else:
            raise AssertionError("an image without the pack was accepted")


def evidence_tests() -> None:
    config = json.loads((ROOT / "tools" / "edgebench" / "benchmark.json").read_text())
    assert config["board_verified"] is False
    assert config["energy"]["measurement"] == "unmeasured"
    raw = {
        "schema": "edgebench-raw-v1", "environment": "QEMU-HVF", "board_verified": False,
        "proof_of_security": False, "kernel": {"sha256": "a" * 64},
        "disk": {"sha256": "b" * 64}, "fatal_error": None,
        "energy": config["energy"],
        "rows": [
            {"type": "quality", "model": "primary", "correct": True, "answer_nonempty": True,
             "confidence": {"mean_milli": 900}, "console_latency_ms": 100.0},
            {"type": "quality", "model": "primary", "correct": False, "answer_nonempty": True,
             "confidence": {"mean_milli": 200}, "console_latency_ms": 200.0},
            {"type": "performance", "model": "primary", "runs": 2, "mismatches": 0},
            {"type": "agent_plan", "model": "primary", "pass": 9, "total": 10},
            {"type": "agent_run", "model": "primary", "complete": 1, "total": 1},
            {"type": "quality", "model": "planner", "correct": False, "answer_nonempty": True,
             "confidence": {"mean_milli": 100}, "console_latency_ms": 50.0},
            {"type": "performance", "model": "planner", "runs": 3, "mismatches": 1},
        ],
    }
    result = analyze.analyze(raw)
    model = next(model for model in result["models"] if model["model"] == "primary")
    assert model["quality"]["correct"] == 1
    assert model["quality"]["confidence_auroc"] == 1.0
    assert model["agent"]["plan_pass"] == 9 and model["agent"]["run_complete"] == 1
    planner = next(model for model in result["models"] if model["model"] == "planner")
    assert planner["model"] == "planner"
    assert planner["quality"]["correct"] == 0
    assert planner["performance"]["runs"] == 3 and planner["performance"]["mismatches"] == 1
    assert result["board_verified"] is False and result["proof_of_security"] is False
    assert "QEMU-HVF" in analyze.markdown(result)


def main() -> None:
    metric_tests()
    parser_tests()
    agent_run_tests()
    pack_location_tests()
    evidence_tests()
    print("PASS: test_edgebench")


if __name__ == "__main__":
    main()
