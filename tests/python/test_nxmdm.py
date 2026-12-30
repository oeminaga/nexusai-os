"""tools/nxmdm.py is the host mirror of crates/nxmdm: both must give
the verdicts in tests/fixtures/mdm/expect.txt (the Rust side is
crates/nxmdm/tests/rules.rs)."""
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
    try:
        nxmdm.read_profile(FIXTURES / f"{name}.conf")
        got = "ok"
    except nxmdm.Refusal as err:
        got = err.code
    assert got == want


def test_every_fixture_is_listed():
    assert sorted(p.stem for p in FIXTURES.glob("*.conf")) == sorted(name for name, _ in CASES)


def test_new_round_trips_and_report_reads():
    digest = "ab" * 32
    text = nxmdm.render("ward3-bed2", 4, "door-alert", ["hello", f"tally={digest}"], days=2)
    doc = nxmdm.parse(text)
    assert doc["device"] == "ward3-bed2" and doc["seq"] == 4
    assert doc["startup"] == "door-alert" and doc["required"] == {"hello": None, "tally": digest}
    report = nxmdm.parse_report(
        "nxmdm-report 2\ndevice ward3-bed2\nos 0.7.0\nprofile-seq 4\nlast-command 2\n"
        f"startup door-alert\ncommand 2 needs-person reboot\napp door-alert python {digest}\n"
        "missing hello\ndifferent door-alert\ncompliant no\nend\n")
    assert report["missing"] == ["hello"] and report["different"] == ["door-alert"]
    assert report["apps"] == {"door-alert": ("python", digest)}
    assert report["commands"] == [(2, "needs-person", "reboot")]


def test_an_app_to_keep_running():
    text = nxmdm.render("a", 1, "keep:door-alert", [])
    assert "\nstartup keep door-alert\n" in text
    assert nxmdm.parse(text)["startup"] == "keep:door-alert"


def test_the_time_a_profile_may_last():
    for days in (0, 366):
        with pytest.raises(ValueError):
            nxmdm.render("a", 1, None, [], days=days)


def test_an_expired_profile_is_not_signed(tmp_path, capsys):
    old = tmp_path / "old.conf"
    old.write_text("nxmdm 2\ndevice a\nseq 1\nexpires 2020-01-01T00:00Z\nend\n")
    assert nxmdm.main(["sign", str(old), "--key", "none.pem"]) == 1
    assert "future" in capsys.readouterr().err


def test_the_upload_text():
    # The same bytes as `upload_text_survives_a_browser` in
    # server/certsvc/src/mdm_admin.rs.
    text = nxmdm.upload_text(b"nxmdm 2\n", b"sig")
    assert text == ("-----BEGIN NXMDM PROFILE-----\nTlhNUDAwMDEIAAAAAwAAAG54bWRtIDIKc2ln\n"
                    "-----END NXMDM PROFILE-----\n")


def test_new_writes_commands():
    text = nxmdm.render("a", 2, None, [], ["1 run-app hello", "2 reboot"])
    assert [c[0] for c in nxmdm.parse(text)["commands"]] == [1, 2]


def test_fleet_file_and_rows():
    fleet = nxmdm.parse_fleet("# ward 3\nward3-bed1 10.0.0.11\nward3-bed2 10.0.0.12 2222  # bench\n")
    assert fleet[1] == {"device": "ward3-bed2", "host": "10.0.0.12", "port": 2222}
    for bad in ("ward3-bed1\n", "a 1 2 3\n", "a h 70000\n", "a h\na h2\n"):
        with pytest.raises(ValueError):
            nxmdm.parse_fleet(bad)
    report = nxmdm.parse_report("nxmdm-report 2\ndevice ward3-bed2\nos 0.7.0\nprofile-seq 4\n"
                                "startup door-alert\nmissing hello\nprofile-refused MD08 older-seq\ncompliant no\nend\n")
    row = nxmdm.fleet_row(fleet[1], report)
    assert row[3:6] == ["4", "door-alert", "no"] and row[6] == "missing hello, refused MD08 older-seq"
    # A report from another device is never shown as this one's.
    assert nxmdm.fleet_row(fleet[0], report)[5:] == ["-", "report is from ward3-bed2"]
    assert nxmdm.fleet_row(fleet[0], None, "unreachable")[6] == "unreachable"


def test_a_lock_is_written_and_shown():
    assert nxmdm.parse(nxmdm.render("a", 2, None, [], lock="on"))["lock"] == "on"
    row = nxmdm.fleet_row({"device": "a", "host": "h"}, nxmdm.parse_report(
        "nxmdm-report 2\ndevice a\nlock off local\ncompliant yes\nend\n"))
    assert row[6] == "unlocked at the device"


def test_a_bluetooth_policy(tmp_path, capsys):
    sensors = ["aa:bb:cc:dd:ee:ff", "c4:11:22:33:44:55 random"]
    out = tmp_path / "bt.conf"
    assert nxmdm.main(["new", "--device", "a", "--seq", "1", "--bluetooth", "on", "--bluetooth-level", "high",
                       "--bluetooth-allow", sensors[0], "--bluetooth-allow", sensors[1], "--out", str(out)]) == 0
    assert nxmdm.read_profile(out)["bluetooth"] == {"on": True, "level": "high", "sensors": sensors}
    assert nxmdm.main(["check", str(out)]) == 0
    assert "bluetooth on, level high, 2 sensor(s)" in capsys.readouterr().out
    for given, want in ((None, None), ("unmanaged", "unmanaged"),
                        ({"on": False}, {"on": False, "level": "standard", "sensors": []})):
        assert nxmdm.parse(nxmdm.render("a", 1, None, [], bluetooth=given))["bluetooth"] == want
    # Options that would be left out of the file without a word.
    for more in (["--bluetooth-level", "high"], ["--bluetooth-allow", sensors[0]],
                 ["--bluetooth", "unmanaged", "--bluetooth-level", "high"]):
        assert nxmdm.main(["new", "--device", "a", "--seq", "1", *more, "--out", str(out)]) == 1


def test_a_report_with_a_bluetooth_policy():
    report = nxmdm.parse_report("nxmdm-report 2\ndevice a\nbluetooth damaged\ncompliant no\nend\n")
    row = nxmdm.fleet_row({"device": "a", "host": "h"}, report)
    assert "bluetooth damaged" in row[-1]
    report["bluetooth"] = "on high listed 2"
    assert "bluetooth" not in nxmdm.fleet_row({"device": "a", "host": "h"}, report)[-1]
