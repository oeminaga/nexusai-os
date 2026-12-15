"""`nxdev package ...` against a fake OpenSSH runner (no device, no network).
The device side of the same contract is tools/qemu_harness/scenarios/
package_deploy.py (`make test-package-deploy`)."""
import json
import shutil

from test_nxdev_workflow import ROOT, FakeDevice, load_nxdev, run

FIX = ROOT / "tests" / "fixtures" / "package"
REMOTE = "/var/nxpackages/incoming/acme-ward-kit.json"
LISTING = ("agent: package acme-ward-kit 1.0.0 publisher=acme-medical (unverified) signed, "
           "would add:\n  tool acme_time [advisory] -> time status\n"
           "agent: package not installed: repeat with yes --by <admin> <password> <code>\n")


def package_file(tmp_path, fixture="full", name="acme-ward-kit"):
    path = tmp_path / f"{name}.nxpackage.json"
    shutil.copy(FIX / "accept" / f"{fixture}.json", path)
    return path


def signed_pair(nxdev, tmp_path, path):
    """What `nxdev package sign` leaves: the canonical bytes and a .sig.
    The signature itself is the device's to judge (QEMU test), so any bytes
    stand in for it here."""
    _, canonical = nxdev.load_package(str(path), None, None)
    staged = tmp_path / "out" / "acme-ward-kit.json"
    staged.parent.mkdir()
    staged.write_bytes(canonical)
    (tmp_path / "out" / "acme-ward-kit.json.sig").write_bytes(b"NXSC-test")
    return staged


def test_package_new_then_check(tmp_path, capsys):
    nxdev = load_nxdev()
    assert run(nxdev, FakeDevice(), "package", "new", "ward-kit", "--out", str(tmp_path)) == 0
    made = tmp_path / "ward-kit.nxpackage.json"
    assert json.loads(made.read_text())["format"] == "nxpackage/1"
    assert run(nxdev, FakeDevice(), "package", "check", str(made)) == 0
    assert "ok" in capsys.readouterr().out
    # Never overwrites a file a person may have edited.
    assert run(nxdev, FakeDevice(), "package", "new", "ward-kit", "--out", str(tmp_path)) == 2


def test_package_check_reports_the_refusal_code(tmp_path, capsys):
    nxdev = load_nxdev()
    bad = tmp_path / "acme-ward-kit.nxpackage.json"
    refusal = sorted((FIX / "refuse").glob("*.json"))[0]
    shutil.copy(refusal, bad)
    assert run(nxdev, FakeDevice(), "package", "check", str(bad)) == 2
    assert "nxdev: PK" in capsys.readouterr().err


def test_push_refuses_an_unsigned_package_that_needs_a_signature(tmp_path, capsys):
    nxdev = load_nxdev()
    device = FakeDevice()
    assert run(nxdev, device, "package", "push", str(package_file(tmp_path))) == 2
    assert "sign it" in capsys.readouterr().err
    assert device.files == {} and device.exec_lines == []


def test_push_signed_uploads_both_files_and_leaves_the_sign_in_to_a_person(tmp_path, capsys):
    nxdev = load_nxdev()
    path = package_file(tmp_path)
    staged = signed_pair(nxdev, tmp_path, path)
    device = FakeDevice({"agent package install": LISTING})
    assert run(nxdev, device, "package", "push", str(path), "--signed", str(staged)) == 3
    assert sorted(device.files) == [REMOTE, REMOTE + ".sig"]
    assert device.files[REMOTE] == staged.read_bytes()
    # One console line, and it carries no sign-in: a password in an ssh
    # argument would be readable in the local process list.
    assert device.exec_lines == [f"agent package install {REMOTE}"]
    out = capsys.readouterr().out
    assert "NOT installed" in out and f"agent package install {REMOTE} yes --by <admin>" in out


def test_push_refuses_a_signed_copy_that_no_longer_matches_the_source(tmp_path, capsys):
    nxdev = load_nxdev()
    path = package_file(tmp_path)
    staged = signed_pair(nxdev, tmp_path, path)
    document = json.loads(path.read_text())
    document["version"] = "1.0.1"
    path.write_text(json.dumps(document))
    device = FakeDevice()
    assert run(nxdev, device, "package", "push", str(path), "--signed", str(staged)) == 2
    assert "sign it again" in capsys.readouterr().err
    assert device.files == {}


def test_push_skills_only_installs_without_a_signature(tmp_path):
    nxdev = load_nxdev()
    path = package_file(tmp_path, "skills-only", "os-looks")
    device = FakeDevice({"agent package install":
                         "agent: package installed os-looks 0.2.0 publisher=acme-medical "
                         "(unverified) unsigned tools=0 skills=1 prompts=0 policies=0 agents=0\n"})
    assert run(nxdev, device, "package", "push", str(path)) == 0
    assert list(device.files) == ["/var/nxpackages/incoming/os-looks.json"]


def test_push_fails_on_a_device_refusal(tmp_path):
    nxdev = load_nxdev()
    path = package_file(tmp_path, "skills-only", "os-looks")
    device = FakeDevice({"agent package install": "agent: package refused: name taken\n"})
    assert run(nxdev, device, "package", "push", str(path)) == 1


def test_remove_of_a_signed_package_is_left_to_an_admin(capsys):
    nxdev = load_nxdev()
    device = FakeDevice({"agent package remove": "agent: package refused: user: sign-in needed "
                         "(a signed package: --by <admin> <password> <code>)\n"})
    assert run(nxdev, device, "package", "remove", "acme-ward-kit") == 3
    assert "agent package remove acme-ward-kit --by <admin>" in capsys.readouterr().out
    device = FakeDevice({"agent package remove": "agent: package removed os-looks\n"})
    assert run(nxdev, device, "package", "remove", "os-looks") == 0
