"""Host validator tools/nxworkflow.py, held to the kernel parser
(src/kernel/workflow_file.rs) by the fixtures in tests/fixtures/workflow/.
The Rust side reads the same files (`workflow_fixtures_*`)."""
import json
import pathlib
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

import nxworkflow  # noqa: E402

FIX = ROOT / "tests" / "fixtures" / "workflow"


def code_of(path):
    try:
        nxworkflow.validate(nxworkflow.load(path))
    except nxworkflow.WorkflowError as err:
        return err.code
    return "accepted"


def test_fixtures_accept():
    files = sorted((FIX / "accept").glob("*.json"))
    assert len(files) == 3
    for path in files:
        assert code_of(path) == "accepted", path.name


def test_fixtures_refuse():
    files = sorted((FIX / "refuse").glob("*.json"))
    assert len(files) >= 30
    for path in files:
        want = path.with_suffix(".code").read_text().strip()
        assert code_of(path) == want, path.name


def test_oversize_is_wf02(tmp_path):
    path = tmp_path / "big.workflow.json"
    path.write_text(" " * 65537)
    assert code_of(path) == "WF02"


def test_stem_mismatch_is_wf06():
    doc = nxworkflow.load(FIX / "accept" / "minimal.json")
    nxworkflow.validate(doc, stem="os-look")
    with pytest.raises(nxworkflow.WorkflowError) as err:
        nxworkflow.validate(doc, stem="other")
    assert err.value.code == "WF06"


def test_unknown_tool_is_wf09():
    doc = nxworkflow.load(FIX / "accept" / "full.json")
    nxworkflow.validate(doc, tools={"status", "storage_status", "agent_journal"})
    with pytest.raises(nxworkflow.WorkflowError) as err:
        nxworkflow.validate(doc, tools={"status"})
    assert err.value.code == "WF09"
    assert "storage_status" in str(err.value)


def test_canonical_json_is_stable_and_ordered():
    doc = nxworkflow.load(FIX / "accept" / "full.json")
    shuffled = dict(reversed(list(doc.items())))
    out = nxworkflow.canonical_json(shuffled)
    assert out == nxworkflow.canonical_json(doc)
    assert out.endswith(b"\n")
    assert list(json.loads(out))[:4] == ["format", "name", "version", "publisher"]


def test_yaml_equals_json(tmp_path):
    yaml = pytest.importorskip("yaml")
    doc = nxworkflow.load(FIX / "accept" / "full.json")
    path = tmp_path / "ward-morning-check.workflow.yaml"
    path.write_text(yaml.safe_dump(json.loads(json.dumps(doc)), sort_keys=False))
    loaded = nxworkflow.load(path)
    nxworkflow.validate(loaded, stem=nxworkflow.stem_of(path))
    assert nxworkflow.canonical_json(loaded) == nxworkflow.canonical_json(doc)


def test_yaml_duplicate_key_is_wf05(tmp_path):
    pytest.importorskip("yaml")
    path = tmp_path / "x.workflow.yaml"
    path.write_text("format: nxworkflow/1\nname: a\nname: b\n")
    assert code_of(path) == "WF05"


def test_stem_of_strips_the_workflow_suffix():
    assert nxworkflow.stem_of(pathlib.Path("a/ward-check.workflow.yaml")) == "ward-check"
    assert nxworkflow.stem_of(pathlib.Path("ward-check.json")) == "ward-check"


def test_seed_tools_come_from_the_repo():
    tools = nxworkflow.seed_tools(ROOT)
    assert {"status", "storage_status", "agent_journal"} <= tools


@pytest.mark.parametrize("yaml_form", [False, True])
def test_starter_validates(tmp_path, yaml_form):
    if yaml_form:
        pytest.importorskip("yaml")
    suffix = ".workflow.yaml" if yaml_form else ".workflow.json"
    path = tmp_path / ("my-check" + suffix)
    path.write_text(nxworkflow.starter("my-check", yaml_form))
    doc = nxworkflow.load(path)
    nxworkflow.validate(doc, stem="my-check", tools=nxworkflow.seed_tools(ROOT))


def test_refusal_detail_never_carries_file_text_that_can_forge_a_line(tmp_path):
    for key in ("x\nnxdev: workflow ward ok", "x\x1b[2Jy", "k" * 5000):
        path = tmp_path / "ward.workflow.json"
        path.write_text(json.dumps({"format": "nxworkflow/1", key: 1}), encoding="utf-8")
        with pytest.raises(nxworkflow.WorkflowError) as refused:
            nxworkflow.validate(nxworkflow.load(path), stem="ward")
        assert refused.value.code == "WF05"
        text = str(refused.value)
        assert len(text) <= 80 and "\n" not in text and "\x1b" not in text and " ok" not in text
    dup = tmp_path / "dup.workflow.json"
    dup.write_text('{"format":"nxworkflow/1","a\\nb":1,"a\\nb":2}', encoding="utf-8")
    with pytest.raises(nxworkflow.WorkflowError) as refused:
        nxworkflow.validate(nxworkflow.load(dup))
    assert "\n" not in str(refused.value)


def test_committed_editor_schema_matches_the_rules():
    """tools/vscode-nexusai/schemas/workflow.schema.json is generated:
    `python3 tools/nxworkflow.py --emit-schema > <that file>`."""
    import nxworkflow
    committed = ROOT / "tools" / "vscode-nexusai" / "schemas" / "workflow.schema.json"
    assert committed.read_text(encoding="utf-8") == json.dumps(nxworkflow.json_schema(), indent=2) + "\n"


# Review minors, 2026-12-06 --------------------------------------------------

def _minimal():
    return json.loads((FIX / "accept" / "minimal.json").read_text())


def test_text_utf8_cannot_carry_is_wf01_not_a_traceback(tmp_path):
    path = tmp_path / "os-look.workflow.json"
    path.write_text(json.dumps(_minimal()).replace("Show", "\\ud800Show"))
    assert code_of(path) == "WF01"


def test_yaml_complex_key_is_wf01_not_a_traceback(tmp_path):
    pytest.importorskip("yaml")
    path = tmp_path / "x.workflow.yaml"
    path.write_text("format: nxworkflow/1\n? [a, b]\n: 1\n")
    assert code_of(path) == "WF01"


def test_the_caps_keep_the_stored_form_under_64k():
    # The device also refuses (WF02) a file whose stored SKILL.md passes
    # 64 KiB.  With every cap at its maximum the stored form stays under it,
    # so that refusal is a backstop on both sides, never a second rule.
    ids = ["s%02d" % i + "x" * 29 for i in range(64)]
    steps = [{"id": ids[i], "cmd": "handbook_search " + "x" * 240,
              "needs": ids[max(0, i - 16):i]} for i in range(64)]
    doc = dict(_minimal(), guidance="g" * 4096, steps=steps,
               examples=["e" * 160] * 16, tags=["t" * 32] * 16)
    nxworkflow.validate(doc)
    assert len(nxworkflow.skill_markdown(doc).encode()) <= nxworkflow.MAX_BYTES


def test_stored_form_equals_the_fixture_rendering():
    for path in sorted((FIX / "accept").glob("*.json")):
        expected = path.with_suffix(".skill.md").read_text()
        assert nxworkflow.skill_markdown(nxworkflow.load(path)) == expected, path.name
