"""tools/nxmdm.py is the host mirror of src/kernel/mdm_doc.rs: both must give
the verdicts in tests/fixtures/mdm/expect.txt (the Rust side is
`mdm_doc_tests` in tests/kernel_unit_tests.rs)."""
import pathlib
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import nxmdm  # noqa: E402

FIXTURES = REPO / "tests" / "fixtures" / "mdm"
CASES = [line.split() for line in (FIXTURES / "expect.txt").read_text().splitlines() if line]


@pytest.mark.parametrize("name,want", CASES)
def test_fixture_verdict(name, want):
    text = (FIXTURES / f"{name}.conf").read_text()
    try:
        nxmdm.parse(text)
        got = "ok"
    except nxmdm.Refusal as err:
        got = err.code
    assert got == want


def test_every_fixture_is_listed():
    assert sorted(p.stem for p in FIXTURES.glob("*.conf")) == sorted(name for name, _ in CASES)


def test_new_round_trips_and_report_reads():
    text = nxmdm.render("ward3-bed2", 4, "door-alert", ["hello"])
    doc = nxmdm.parse(text)
    assert doc["device"] == "ward3-bed2" and doc["seq"] == 4
    assert doc["startup"] == "door-alert" and doc["required"] == ["hello"]
    report = ("nxmdm-report 1\ndevice ward3-bed2\nos 0.7.0\nprofile-seq 4\nlast-command 0\n"
              "startup door-alert\napp door-alert python\nmissing hello\ncompliant no\nend\n")
    got = nxmdm.parse_report(report)
    assert got["compliant"] == "no" and got["missing"] == ["hello"]
    assert got["apps"] == {"door-alert": "python"}


def test_new_writes_commands():
    text = nxmdm.render("*", 2, None, [], ["1 run-app hello", "2 reboot"])
    assert [c[0] for c in nxmdm.parse(text)["commands"]] == [1, 2]


def test_fleet_file_and_rows():
    fleet = nxmdm.parse_fleet("# ward 3\nward3-bed1 10.0.0.11\nward3-bed2 10.0.0.12 2222  # bench\n")
    assert fleet[1] == {"device": "ward3-bed2", "host": "10.0.0.12", "port": 2222}
    for bad in ("ward3-bed1\n", "a 1 2 3\n", "a h 70000\n", "a h\na h2\n"):
        with pytest.raises(ValueError):
            nxmdm.parse_fleet(bad)
    report = nxmdm.parse_report("nxmdm-report 1\ndevice ward3-bed2\nos 0.7.0\nprofile-seq 4\n"
                                "startup door-alert\nmissing hello\nprofile-refused MD08\ncompliant no\nend\n")
    row = nxmdm.fleet_row(fleet[1], report)
    assert row[3:6] == ["4", "door-alert", "no"] and row[6] == "missing hello, refused MD08"
    # A report from another device is never shown as this one's.
    assert nxmdm.fleet_row(fleet[0], report)[5:] == ["-", "report is from ward3-bed2"]
    assert nxmdm.fleet_row(fleet[0], None, "unreachable")[6] == "unreachable"
