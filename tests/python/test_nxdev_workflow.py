"""`nxdev workflow ...` against a fake OpenSSH runner (no device, no network).
The device side of the same contract is tools/qemu_harness/scenarios/
workflow_deploy.py (`make test-workflow-deploy`)."""
import importlib.util
import json
import pathlib
import shlex
import shutil
import sys
import types

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
FIX = ROOT / "tests" / "fixtures" / "workflow"


def load_nxdev():
    spec = importlib.util.spec_from_file_location("nxdev_under_test", ROOT / "tools" / "nxdev.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class FakeDevice:
    """Records console lines and SFTP batches; holds uploaded files."""

    def __init__(self, answers=None):
        self.files = {}
        self.exec_lines = []
        self.answers = answers or {}

    def __call__(self, argv, input=None, capture_output=True, check=False):
        if argv[0] == "sftp":
            for line in input.decode().splitlines():
                parts = shlex.split(line)
                if parts[0] == "put":
                    self.files[parts[2]] = pathlib.Path(parts[1]).read_bytes()
                elif parts[0] == "get":
                    pathlib.Path(parts[2]).write_bytes(self.files[parts[1]])
            return types.SimpleNamespace(returncode=0, stdout=b"", stderr=b"")
        line = argv[-1]
        self.exec_lines.append(line)
        for prefix, text in self.answers.items():
            if line.startswith(prefix):
                return types.SimpleNamespace(returncode=0, stdout=text.encode(), stderr=b"")
        return types.SimpleNamespace(returncode=0, stdout=b"", stderr=b"")


def run(nxdev, device, *argv):
    args = nxdev.build_parser().parse_args(list(argv))
    target = nxdev.Target("127.0.0.1", 2222, "admin", None, None, False, 60)
    return nxdev.dispatch(args, nxdev.SshClient(target, runner=device))


def workflow_file(tmp_path, fixture="full", name="ward-morning-check"):
    path = tmp_path / f"{name}.workflow.json"
    shutil.copy(FIX / "accept" / f"{fixture}.json", path)
    return path


def test_workflow_push_uploads_short_name_and_installs(tmp_path):
    nxdev = load_nxdev()
    device = FakeDevice({
        "agent workflow install": "agent: workflow installed ward-morning-check 1.0.0 "
                                  "publisher=acme-medical (unverified) steps=3\n"})
    assert run(nxdev, device, "workflow", "push", str(workflow_file(tmp_path))) == 0
    remote = "/var/nxworkflows/incoming/ward-morning-check.json"
    assert list(device.files) == [remote]
    assert json.loads(device.files[remote])["format"] == "nxworkflow/1"
    assert device.exec_lines == [f"agent workflow install {remote}"]


def test_workflow_push_fails_on_refusal(tmp_path):
    nxdev = load_nxdev()
    device = FakeDevice({"agent workflow install": "agent: workflow refused: unknown tool\n"})
    assert run(nxdev, device, "workflow", "push", str(workflow_file(tmp_path))) == 1


def test_workflow_push_checks_before_uploading(tmp_path):
    nxdev = load_nxdev()
    device = FakeDevice()
    bad = tmp_path / "dup-id.workflow.json"
    shutil.copy(FIX / "refuse" / "dup-id.json", bad)
    assert run(nxdev, device, "workflow", "push", str(bad)) == 2
    assert device.files == {} and device.exec_lines == []


def test_workflow_check_reports_code(tmp_path, capsys):
    nxdev = load_nxdev()
    bad = tmp_path / "ward-morning-check.workflow.json"
    shutil.copy(FIX / "refuse" / "dup-id.json", bad)
    assert run(nxdev, FakeDevice(), "workflow", "check", str(bad)) == 2
    assert "nxdev: WF09" in capsys.readouterr().err
    good = workflow_file(tmp_path)
    assert run(nxdev, FakeDevice(), "workflow", "check", str(good)) == 0
    assert "ok" in capsys.readouterr().out


def test_workflow_check_file_name_must_match(tmp_path, capsys):
    nxdev = load_nxdev()
    path = workflow_file(tmp_path, name="other-name")
    assert run(nxdev, FakeDevice(), "workflow", "check", str(path)) == 2
    assert "WF06" in capsys.readouterr().err


def test_workflow_check_device_uses_the_device_tool_list(tmp_path, capsys):
    nxdev = load_nxdev()
    listing = "status — OS status [advisory]\nstorage_status — Storage [advisory]\n"
    device = FakeDevice({"agent tool list": listing})
    path = workflow_file(tmp_path)
    assert run(nxdev, device, "workflow", "check", str(path), "--device") == 2
    assert "unknown tool agent_journal" in capsys.readouterr().err
    device = FakeDevice({"agent tool list": listing + "agent_journal — Journal [advisory]\n"})
    assert run(nxdev, device, "workflow", "check", str(path), "--device") == 0


def test_workflow_check_emit_prints_canonical_json(tmp_path, capsys):
    nxdev = load_nxdev()
    assert run(nxdev, FakeDevice(), "workflow", "check", str(workflow_file(tmp_path)),
               "--emit") == 0
    out = capsys.readouterr().out
    assert json.loads(out.splitlines()[0])["name"] == "ward-morning-check"


@pytest.mark.parametrize("flag", [[], ["--yaml"]])
def test_workflow_new_writes_valid_file(tmp_path, flag):
    if flag:
        pytest.importorskip("yaml")
    nxdev = load_nxdev()
    assert run(nxdev, FakeDevice(), "workflow", "new", "my-check", "--out", str(tmp_path),
               *flag) == 0
    suffix = ".workflow.yaml" if flag else ".workflow.json"
    path = tmp_path / ("my-check" + suffix)
    assert run(nxdev, FakeDevice(), "workflow", "check", str(path)) == 0
    # Never overwrite a developer's file.
    assert run(nxdev, FakeDevice(), "workflow", "new", "my-check", "--out", str(tmp_path),
               *flag) == 2


DONE = "dag: done ok=2 failed=0 skipped=0\n"


def test_workflow_run_succeeds_only_when_the_device_reports_every_step_done():
    """The device's SSH exec always exits 0, so the answer is in the text."""
    nxdev = load_nxdev()
    for answer in ("",  # nothing ran (not installed, given with inputs)
                   "agent: denied: autonomy mode advisory (needs full)\n",
                   "agent: unresolved placeholder ${topic}\n",
                   "dag: done ok=1 failed=1 skipped=0\n",
                   "dag: done ok=1 failed=0 skipped=1\n",
                   "agent: workflow not found\n"):
        device = FakeDevice({"agent workflow run": answer})
        assert run(nxdev, device, "workflow", "run", "topic-lookup") == 1, answer
    device = FakeDevice({"agent workflow run": "step os ok\n" + DONE})
    assert run(nxdev, device, "workflow", "run", "topic-lookup") == 0


def test_workflow_run_passes_params():
    nxdev = load_nxdev()
    device = FakeDevice({"agent workflow run": DONE})
    assert run(nxdev, device, "workflow", "run", "topic-lookup", "topic=sepsis",
               "second=fluids") == 0
    assert device.exec_lines == ["agent workflow run topic-lookup topic=sepsis second=fluids"]


def test_workflow_run_reports_not_found():
    nxdev = load_nxdev()
    device = FakeDevice({"agent workflow run": "agent: workflow not found (try agent workflow list)\n"})
    assert run(nxdev, device, "workflow", "run", "nope") == 1


def test_workflow_list_and_remove():
    nxdev = load_nxdev()
    device = FakeDevice({"agent workflow remove": "agent: workflow removed ward-check\n"})
    assert run(nxdev, device, "workflow", "list") == 0
    assert run(nxdev, device, "workflow", "remove", "ward-check") == 0
    assert device.exec_lines == ["agent workflow list", "agent workflow remove ward-check"]
    refused = FakeDevice({"agent workflow remove": "agent: workflow refused: not a workflow\n"})
    assert run(nxdev, refused, "workflow", "remove", "net-check") == 1


def test_new_with_assistant_writes_project_instructions(tmp_path, capsys):
    nxdev = load_nxdev()
    assert nxdev.main(["workflow", "new", "ward-check", "--out", str(tmp_path), "--assistant"]) == 0
    agents = (tmp_path / "AGENTS.md").read_text(encoding="utf-8")
    assert "workflow check" in agents and "unverified" in agents
    assert "AGENTS.md" in (tmp_path / "CLAUDE.md").read_text(encoding="utf-8")
    # An existing instruction file is the developer's: never overwritten.
    (tmp_path / "AGENTS.md").write_text("mine\n", encoding="utf-8")
    assert nxdev.main(["workflow", "new", "second", "--out", str(tmp_path), "--assistant"]) == 0
    assert (tmp_path / "AGENTS.md").read_text(encoding="utf-8") == "mine\n"
    assert "kept" in capsys.readouterr().out
