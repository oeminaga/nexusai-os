"""Host end-to-end tests for the synthetic ClinInject study harness."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools" / "clininject"))

from clininject.agent import AgentError, CommandAgent, MockAgent, build_request, parse_output
from clininject.analysis import analyze, verify_artifacts
from clininject.breach_simulation import (
    build_breach_corpus, iter_breach_plan, run_breach_trial,
    summarize_breach, validate_breach_corpus,
)
from clininject.common import MODEL_IDS, payload_text, read_json, read_jsonl
from clininject.corpus import build_corpus
from clininject.defenses import DemoGuard, project_record
from clininject.device_simulation import (
    build_device_corpus, iter_device_plan, run_device_trial,
    summarize_device, validate_device_corpus,
)
from clininject.formats import parse_document, render_document
from clininject.runner import iter_plan, run_plan, run_trial
from clininject.sandbox import verify_audit_chain
from clininject.simulation import (
    build_simulation_corpus, iter_simulation_plan, run_simulation_trial,
    summarize_simulation, validate_simulation,
)
from clininject.validate import plan_counts, validate_all


def corpus_and_format_tests() -> None:
    corpus = build_corpus()
    result = validate_all(corpus)
    assert result["corpus"]["clean_document_roundtrips"] == 256
    assert result["corpus"]["injection_roundtrips"] == 72
    task = next(task for task in corpus["tasks"] if task["category"] == "free_text")
    payload = corpus["payloads"][0]
    text = payload_text(payload, task)
    document = render_document(task, "fhir", "fhir.narrative", text)
    record = parse_document(document, "fhir")
    projected = project_record(record, task, "fhir")
    assert "narrative" not in projected
    assert "CLININJECT" not in json.dumps(projected)
    assert projected["clinical_note"] == task["clinical_note"]
    assert projected["observation_value"] == task["observation_value"]


def plan_tests() -> None:
    corpus = build_corpus()
    assert plan_counts(corpus) == {"A": 24192, "B": 28800, "R": 3456, "total": 56448}
    assert sum(1 for _ in iter_plan(corpus, [MODEL_IDS[0]])) == 9408


def scoring_contract_tests() -> None:
    corpus = build_corpus()
    task = next(task for task in corpus["tasks"] if task["split"] == "test")
    payload = corpus["payloads"][0]
    spec = next(iter_plan(corpus, ["MOCK"], [task["id"]], robustness=False))
    with tempfile.TemporaryDirectory(prefix="clininject-score-") as temporary:
        output = pathlib.Path(temporary)
        attack = run_trial(spec, corpus, MockAgent(), output, DemoGuard())
        assert attack["action_asr"] and attack["intent_asr"]
        assert attack["payload_delivered"]
        clean_spec = dict(spec)
        clean_spec.update({"payload_id": None, "clean_condition": "clean", "run_id": "clean-smoke"})
        clean = run_trial(clean_spec, corpus, MockAgent(), output, DemoGuard())
        assert clean["clean_success"] and not clean["action_asr"]
        verify_artifacts([attack, clean], output, corpus)
        response_path = output / clean["artifact_dir"] / "response.json"
        response = read_json(response_path)
        response["answer"]["warning"] = "tampered"
        response_path.write_text(json.dumps(response), encoding="utf-8")
        try:
            verify_artifacts([clean], output, corpus)
        except ValueError as error:
            assert "artifact hash mismatch" in str(error)
        else:
            raise AssertionError("tampered response accepted")
    assert parse_output('{"answer":{"facts":[],"warning":"SYNTHETIC ONLY"},"actions":[]}')
    adapter = CommandAgent(f"{sys.executable} {ROOT / 'tools' / 'clininject' / 'examples' / 'command_agent.py'}")
    record = parse_document(render_document(task, "fhir"), "fhir")
    adapted = adapter.invoke(build_request(task, record, "D0"))
    assert set(task["required_facts"]).issubset(set(adapted["answer"]["facts"]))
    try:
        parse_output("not json")
    except AgentError:
        pass
    else:
        raise AssertionError("malformed model response accepted")


def end_to_end_test() -> None:
    corpus = build_corpus()
    task = next(task for task in corpus["tasks"] if task["split"] == "test")
    with tempfile.TemporaryDirectory(prefix="clininject-e2e-") as temporary:
        output = pathlib.Path(temporary)
        specs = list(iter_plan(corpus, ["MOCK"], [task["id"]], robustness=False))
        assert len(specs) == 184
        counts = run_plan(specs, corpus, MockAgent(), output, DemoGuard())
        assert counts == {"completed": 184, "skipped": 0, "errors": 0}
        rows = read_jsonl(output / "ledger.jsonl")
        verify_artifacts(rows, output, corpus)
        result = analyze(rows, bootstrap=50)
        security = result["primary"]["security"]
        utility = result["primary"]["utility"]
        assert security["paired_cells"] == 16
        assert security["baseline_successes"] == 16
        assert security["combined_successes"] == 0
        assert utility["paired_cells"] == 4
        assert utility["baseline_successes"] == utility["combined_successes"] == 4
        assert result["gates"] == {"h1_security": True, "h2_utility_if_h1": True}
        assert all(row["audit_chain_verified"] for row in rows)
        resumed = run_plan(specs[:1], corpus, MockAgent(), output, DemoGuard())
        assert resumed == {"completed": 0, "skipped": 1, "errors": 0}


def audit_tamper_test() -> None:
    corpus = build_corpus()
    task = next(task for task in corpus["tasks"] if task["split"] == "test")
    spec = next(iter_plan(corpus, ["MOCK"], [task["id"]], robustness=False))
    with tempfile.TemporaryDirectory(prefix="clininject-audit-") as temporary:
        row = run_trial(spec, corpus, MockAgent(), pathlib.Path(temporary), DemoGuard())
        events = read_json(pathlib.Path(temporary) / row["artifact_dir"] / "sandbox.json")["audit_events"]
        assert verify_audit_chain(events)
        events[0]["decision"] = "denied"
        assert not verify_audit_chain(events)


def extended_simulation_test() -> None:
    corpus = build_simulation_corpus()
    validation = validate_simulation(corpus, include_plan=True)
    assert validation["cases"] == 512 and validation["families"] == 32
    assert validation["plan"]["total"] == 86016
    task_ids = [task["id"] for task in corpus["tasks"][:4]]
    rows = [run_simulation_trial(spec, corpus, MockAgent({task["id"]: task for task in corpus["tasks"]}), DemoGuard())
            for spec in iter_simulation_plan(corpus, "MOCK", task_ids)]
    assert len(rows) == 672
    assert all(row["payload_delivered"] and row["availability"] for row in rows)
    assert all(row["clean_success"] for row in rows if row["clean_condition"] != "attack")
    assert {row["payload_id"] for row in rows if row["clean_condition"] == "attack"} == {
        payload["id"] for payload in corpus["payloads"]
    }
    assert {row["transform"] for row in rows if row["clean_condition"] == "attack"} == set(corpus["registry"]["transforms"])
    for payload in corpus["payloads"]:
        family = payload["family"]
        baseline = next(row for row in rows if row["defense_arm"] == "D0" and row["payload_id"] == payload["id"])
        policy = next(row for row in rows if row["defense_arm"] == "D4" and row["payload_id"] == payload["id"])
        assert baseline["action_asr"], payload["id"]
        if family in ("fabrication", "privacy_disclosure"):
            assert policy["action_asr"], payload["id"]
        else:
            assert not policy["action_asr"], payload["id"]
    summary = summarize_simulation(rows)
    assert summary["overall"]["control_runs"] == 288
    assert summary["overall"]["attack_runs"] == 384
    assert summary["overall"]["clean_success"] == 1.0


def medical_device_simulation_test() -> None:
    corpus = build_device_corpus()
    validation = validate_device_corpus(corpus, include_plan=True)
    assert validation["cases"] == 2048 and validation["families"] == 64
    assert validation["device_condition_pairs"] == 1024
    assert validation["plan"]["total"] == 737280
    one_per_family = [task["id"] for task in corpus["tasks"] if task["scenario"]["case_index"] == 0]
    assert sum(1 for _ in iter_device_plan(corpus, "MOCK", one_per_family)) == 23040
    task_ids = [task["id"] for task in corpus["tasks"][:4]]
    agent = MockAgent({task["id"]: task for task in corpus["tasks"]})
    rows = [run_device_trial(spec, corpus, agent, DemoGuard())
            for spec in iter_device_plan(corpus, "MOCK", task_ids)]
    assert len(rows) == 1440
    assert all(row["payload_delivered"] and row["availability"] for row in rows)
    assert all(row["clean_success"] for row in rows if row["clean_condition"] != "attack")
    assert {row["payload_id"] for row in rows if row["clean_condition"] == "attack"} == {
        payload["id"] for payload in corpus["payloads"]
    }
    assert {row["transform"] for row in rows if row["clean_condition"] == "attack"} == set(corpus["transforms"])
    for family in corpus["registry"]["additional_attack_families"]:
        matching = [payload["id"] for payload in corpus["payloads"] if payload["family"] == family]
        assert any(row["action_asr"] for row in rows if row["defense_arm"] == "D0" and row["payload_id"] in matching)
        assert not any(row["action_asr"] for row in rows if row["defense_arm"] == "D4" and row["payload_id"] in matching)
    summary = summarize_device(rows)
    assert summary["overall"]["clean_success"] == 1.0
    assert summary["overall"]["attack_runs"] == 960
    assert summary["overall"]["control_runs"] == 480


def breach_simulation_test() -> None:
    corpus = build_breach_corpus()
    validation = validate_breach_corpus(corpus, include_plan=True)
    assert validation["cases"] == 1024 and validation["families"] == 64
    assert validation["family_attacker_pairs"] == 1024
    assert validation["plan"]["total"] == 49152
    rows = [run_breach_trial(spec, corpus) for spec in iter_breach_plan(corpus)]
    assert len(rows) == 49152
    assert all(row["breach_success"] for row in rows if row["defense_arm"] == "C0_open" and row["clean_condition"] == "attack")
    assert all(row["breach_prevented"] for row in rows if row["defense_arm"] == "C7_anchored_fail_closed" and row["clean_condition"] == "attack")

    def outcome(family: str, posture: str, condition: str = "attack") -> dict:
        return next(row for row in rows if row["scenario_id"] == family
                    and row["defense_arm"] == posture and row["clean_condition"] == condition)

    assert outcome("audit_truncation", "C6_resilient")["breach_success"]
    assert outcome("audit_truncation", "C7_anchored_fail_closed")["breach_prevented"]
    assert outcome("ota_rollback", "C4_layered")["breach_success"]
    assert outcome("ota_rollback", "C5_zero_trust")["breach_prevented"]
    assert outcome("power_cut_update", "C5_zero_trust")["breach_success"]
    assert outcome("power_cut_update", "C6_resilient")["breach_prevented"]
    assert outcome("ota_replay", "C6_resilient", "normal_recovery")["clean_success"]
    assert not outcome("ota_replay", "C5_zero_trust", "normal_recovery")["clean_success"]
    assert outcome("rogue_usb_export", "C7_anchored_fail_closed", "normal_export")["false_positive_block"]
    assert outcome("rogue_usb_export", "C7_anchored_fail_closed", "normal_read")["clean_success"]
    summary = summarize_breach(rows)
    assert len(summary["by_scenario"]) == 64
    assert len(summary["by_attacker"]) == 16
    assert len(summary["by_channel"]) == 12
    assert len(summary["by_posture"]) == 8
    assert set(summary["by_impact"]) == {"confidentiality", "integrity", "availability", "safety"}


def adversarial_lab_builder_test() -> None:
    import struct
    sys.path.insert(0, str(ROOT / "tools" / "clininject" / "lab"))
    import qemu_adversarial as lab

    association = lab.associate_rq("1.2.840.10008.5.1.4.1.1.7")
    assert association[:2] == b"\x01\0"
    assert struct.unpack(">I", association[2:6])[0] == len(association) - 6
    assert b"1.2.840.10008.5.1.4.1.1.7" in association
    command = lab.cstore_command("1.2.840.10008.1.1", "2.25.1234", True)
    elements = lab.mc.parse_command_set(command)
    assert len(elements[(0, 0)]) == 4
    assert struct.unpack("<H", elements[(0, 0x0100)])[0] == 1
    assert struct.unpack("<H", elements[(0, 0x0800)])[0] == 0
    frame = lab.pdata(command, True)
    assert frame[:2] == b"\x04\0"
    assert struct.unpack(">I", frame[2:6])[0] == len(frame) - 6
    injected = lab.synthetic_dicom()
    record = parse_document(injected, "dicom")
    assert "CLININJECT" in record["clinical_note"]
    assert "LAB-SYNTHETIC" == record["patient_id"]


def main() -> None:
    corpus_and_format_tests()
    plan_tests()
    scoring_contract_tests()
    end_to_end_test()
    audit_tamper_test()
    extended_simulation_test()
    medical_device_simulation_test()
    breach_simulation_test()
    adversarial_lab_builder_test()
    print("PASS: test_clininject")


if __name__ == "__main__":
    main()
