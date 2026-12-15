"""tools/nxgroup.py against the fixtures it shares with the kernel parser
(`crates/nxgroup/tests/decl.rs`).  Regenerate: tests/fixtures/nxgroup/make_fixtures.py."""
import json
import pathlib
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
FIX = ROOT / "tests" / "fixtures" / "nxgroup"
sys.path.insert(0, str(ROOT / "tools"))
import nxgroup  # noqa: E402

JSONS = sorted(FIX.glob("*.json"))


def test_fixtures_present():
    assert len([p for p in JSONS if p.name.startswith("ok_")]) >= 5
    assert len([p for p in JSONS if p.name.startswith("bad_")]) >= 9


@pytest.mark.parametrize("path", JSONS, ids=lambda p: p.stem)
def test_fixture(path):
    doc = json.loads(path.read_text())
    if path.name.startswith("bad_"):
        with pytest.raises(nxgroup.Refused) as e:
            nxgroup.check(doc)
        assert e.value.code == path.name[4:8]
        return
    nxgroup.check(doc)
    assert nxgroup.pack(doc) == path.with_suffix(".nxgr").read_bytes()
    assert nxgroup.report(doc) == (FIX / f"{path.stem}.report.txt").read_text()


def test_report_wording():
    r = (FIX / "ok_same_domain.report.txt").read_text()
    assert "board, card or power fault: NOT survived (losing 'board-a' removes 3 of 3 voters)" in r
    r = (FIX / "ok_dual_none.report.txt").read_text()
    assert "member hang or crash: manual takeover only (two members, no witness)" in r
    r = (FIX / "ok_three_boards.report.txt").read_text()
    assert "board, card or power fault: survived" in r
    for p in FIX.glob("*.report.txt"):
        text = p.read_text()
        assert "repeatable software bug: NOT survived" in text
        assert "fault-free" not in text and "fail-safe" not in text


def test_cli(tmp_path, capsys):
    out = tmp_path / "g.nxgr"
    assert nxgroup.main(["pack", str(FIX / "ok_dual_arbiter.json"), "-o", str(out)]) == 0
    assert out.read_bytes() == (FIX / "ok_dual_arbiter.nxgr").read_bytes()
    assert nxgroup.main(["check", str(FIX / "bad_GR11_required.json")]) == 1
    assert "GR11" in capsys.readouterr().err
    assert not (tmp_path / "x.nxgr").exists()
    assert nxgroup.main(["pack", str(FIX / "bad_GR07_safety_mcu.json"), "-o", str(tmp_path / "x.nxgr")]) == 1
    assert not (tmp_path / "x.nxgr").exists()
