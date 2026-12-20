"""Host validator tools/nxpackage.py, held to the kernel parser
(src/kernel/package_file.rs) by the fixtures in tests/fixtures/package/.
The Rust side reads the same files (`package_fixtures_*`)."""
import json
import pathlib
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

import nxpackage  # noqa: E402

FIX = ROOT / "tests" / "fixtures" / "package"


def code_of(path, **kw):
    try:
        nxpackage.validate(nxpackage.load(path), **kw)
    except nxpackage.PackageError as err:
        return err.code
    return "accepted"


def test_fixtures_accept():
    paths = sorted((FIX / "accept").glob("*.json"))
    assert len(paths) == 3
    for path in paths:
        assert code_of(path) == "accepted", path.name


def test_fixtures_refuse():
    paths = sorted((FIX / "refuse").glob("*.json"))
    assert len(paths) >= 30
    for path in paths:
        want = path.with_suffix(".code").read_text().strip()
        assert code_of(path) == want, path.name


def test_only_skills_and_workflows_may_be_unsigned():
    assert nxpackage.needs_signature(nxpackage.load(FIX / "accept" / "full.json"))
    assert not nxpackage.needs_signature(nxpackage.load(FIX / "accept" / "skills-only.json"))


def test_open_names_are_checked_against_the_catalog():
    path = FIX / "accept" / "full.json"
    tools = nxpackage.nxworkflow.seed_tools(ROOT)
    assert code_of(path, stem="acme-ward-kit", tools=tools,
                   skills=nxpackage.seed_skills(ROOT)) == "accepted"
    assert code_of(path, tools=tools - {"storage_status"}) == "PK14"
    assert code_of(path, stem="other") == "PK06"


def test_canonical_json_is_stable_and_still_valid(tmp_path):
    doc = nxpackage.load(FIX / "accept" / "full.json")
    raw = nxpackage.canonical_json(doc)
    assert raw.endswith(b"\n") and b"\n" not in raw[:-1]
    path = tmp_path / "acme-ward-kit.nxpackage.json"
    path.write_bytes(raw)
    again = nxpackage.load(path)
    nxpackage.validate(again, stem="acme-ward-kit")
    assert nxpackage.canonical_json(again) == raw


def test_yaml_equals_json(tmp_path):
    yaml = pytest.importorskip("yaml")
    doc = json.loads((FIX / "accept" / "full.json").read_text())
    path = tmp_path / "acme-ward-kit.nxpackage.yaml"
    path.write_text(yaml.safe_dump(doc, sort_keys=False))
    loaded = nxpackage.load(path)
    nxpackage.validate(loaded, stem=nxpackage.stem_of(path))
    assert nxpackage.canonical_json(loaded) == nxpackage.canonical_json(doc)


@pytest.mark.parametrize("yaml_form", [False, True])
def test_starter_validates(tmp_path, yaml_form):
    if yaml_form:
        pytest.importorskip("yaml")
    path = tmp_path / ("ward.nxpackage.yaml" if yaml_form else "ward.nxpackage.json")
    path.write_text(nxpackage.starter("ward", yaml_form))
    nxpackage.validate(nxpackage.load(path), stem="ward",
                       tools=nxpackage.nxworkflow.seed_tools(ROOT))


def test_refusal_detail_never_carries_file_text(tmp_path):
    path = tmp_path / "x.nxpackage.json"
    path.write_text(json.dumps({"format": "nxpackage/1", "x\nagent: package installed": 1}))
    with pytest.raises(nxpackage.PackageError) as refused:
        nxpackage.validate(nxpackage.load(path))
    assert refused.value.code == "PK05" and "\n" not in str(refused.value)


def test_committed_editor_schema_matches_the_rules():
    committed = ROOT / "tools" / "vscode-nexusai" / "schemas" / "package.schema.json"
    assert json.loads(committed.read_text()) == nxpackage.json_schema()


def test_playbook_library_examples_resolve_like_the_device():
    """The ops-desk agent follows the ops-playbooks library: resolved only
    with the library given, and the library's plays must fit the agent."""
    ex = ROOT / "examples" / "nxpackages"
    seed_tools = nxpackage.nxworkflow.seed_tools(ROOT)
    seed_skills = nxpackage.seed_skills(ROOT)
    lib = nxpackage.load(ex / "ops-playbooks" / "ops-playbooks.nxpackage.json")
    nxpackage.validate(lib, stem="ops-playbooks", tools=seed_tools, skills=seed_skills)
    assert nxpackage.needs_signature(lib), "playbooks are instruction text"
    books = nxpackage.library_playbooks([lib])
    desk = nxpackage.load(ex / "ops-desk" / "ops-desk.nxpackage.json")
    nxpackage.validate(desk, stem="ops-desk", tools=seed_tools, skills=seed_skills,
                       playbooks=books)
    plays = nxpackage.resolve_plays(desk["agents"][0], books)
    assert [p["do"] for p in plays][:2] == ["status", "system-health"]
    with pytest.raises(nxpackage.PackageError) as refused:
        nxpackage.validate(desk, playbooks={})
    assert refused.value.code == "PK13"
    narrow = json.loads(json.dumps(desk))
    narrow["agents"][0]["skills"].remove("net-check")
    with pytest.raises(nxpackage.PackageError):
        nxpackage.validate(narrow, playbooks=books)
    with pytest.raises(nxpackage.PackageError):
        nxpackage.library_playbooks([lib, lib])
    assert nxpackage.phrase_in("os status", "show the OS-status now")
    assert not nxpackage.phrase_in("bed", "beds")
