"""Host tests of tools/rattle_app.py: no Docker, no network, no compiler.
The real build and run is `make test-rattle-app`."""
import importlib.util
import os
import re
import shutil
import subprocess
import sys

import pytest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
_spec = importlib.util.spec_from_file_location("rattle_app", os.path.join(REPO, "tools", "rattle_app.py"))
ra = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ra)


def _s(text):
    return bytes([len(text)]) + text.encode()


def _module(*entries):
    body = bytes([len(entries)]) + b"".join(entries)
    return b"\0asm\x01\0\0\0" + b"\x01\x04\x01\x60\0\0" + b"\x02" + bytes([len(body)]) + body


def test_imports_of_every_kind():
    m = _module(_s("sys") + _s("write") + b"\0\0",
                _s("env") + _s("t") + b"\x01\x70\x01\x01\x02",
                _s("env") + _s("memory") + b"\x02\x01\x01\x80\x02",
                _s("env") + _s("g") + b"\x03\x7f\0",
                _s("rattle") + _s("abort") + b"\0\0")
    assert ra.imports(m) == [("sys", "write"), ("env", "t"), ("env", "memory"), ("env", "g"), ("rattle", "abort")]


def test_module_without_imports_and_damaged_modules():
    assert ra.imports(b"\0asm\x01\0\0\0") == []
    with pytest.raises(ra.BuildError):
        ra.imports(b"not wasm")
    good = _module(_s("sys") + _s("write") + b"\0\0")
    for cut in range(len(good) - 8, len(good) - 1):
        with pytest.raises(ra.BuildError):
            ra.imports(good[:cut])


def test_unsupported_import_is_refused_by_name():
    ra.check_app_imports([("sys", "write"), ("sys", "openat"), ("sys", "exit_group"), ("rattle", "remainder")])
    for bad in (("sys", "ftruncate"), ("sys", "fsync"), ("sys", "socket"), ("rattle", "spawn"), ("rattle", "fused"), ("env", "memory")):
        with pytest.raises(ra.BuildError, match=re.escape(".".join(bad))):
            ra.check_app_imports([("sys", "write"), bad])


def test_finished_module_may_only_import_what_the_kernel_implements():
    assert {"fd_write", "args_get", "proc_exit"} <= ra.kernel_imports()
    ra.check_final_imports([(ra.WASI, "fd_write")])
    for bad in ((ra.WASI, "sock_send"), ("sys", "write")):
        with pytest.raises(ra.BuildError):
            ra.check_final_imports([bad])


def test_the_adapter_itself_only_uses_calls_the_kernel_implements():
    for name in os.listdir(ra.ADAPTER):
        with open(os.path.join(ra.ADAPTER, name), encoding="utf-8") as fh:
            used = set(re.findall(rf'\(import "{ra.WASI}" "([^"]+)"', fh.read()))
        assert used and used <= ra.kernel_imports(), name


def test_third_party_programs_are_contained_and_pinned():
    argv = ra.container_argv("/src", "/work", "true")
    joined = " ".join(argv)
    for flag in ("--network none", "--cap-drop ALL", "--read-only", "no-new-privileges"):
        assert flag in joined
    assert re.search(r"@sha256:[0-9a-f]{64}$", ra.IMAGE)
    writable = [a for a in argv if a.startswith("type=bind") and not a.endswith(",readonly")]
    assert writable == ["type=bind,src=/work,dst=/work"]
    for _, url, sha, _ in ra.DOWNLOADS:
        assert url.startswith("https://github.com/") and re.fullmatch(r"[0-9a-f]{64}", sha)


def test_a_download_with_the_wrong_hash_is_not_kept(tmp_path, monkeypatch):
    src = tmp_path / "src"
    src.write_bytes(b"tampered")
    monkeypatch.setattr(ra, "CACHE", str(tmp_path / "cache"))
    monkeypatch.setattr(ra, "DOWNLOADS", [("x.tar.gz", src.as_uri(), "0" * 64, [])])
    with pytest.raises(ra.BuildError, match="sha256"):
        ra.fetch()
    assert os.listdir(tmp_path / "cache" / "dl") == []
    assert not ra.tools_ready()


@pytest.mark.parametrize("name", ["Bad", "a" * 25, "a.b"])
def test_bad_app_names(tmp_path, name):
    (tmp_path / name / "src").mkdir(parents=True)
    with pytest.raises(ra.BuildError, match="app name"):
        ra.build(str(tmp_path / name), str(tmp_path / "o"))


def test_missing_source(tmp_path):
    (tmp_path / "app").mkdir()
    with pytest.raises(ra.BuildError, match="main.rt not found"):
        ra.build(str(tmp_path / "app"), str(tmp_path / "o"))


PEAK = os.path.join(REPO, "examples", "rattleapps", "peak")


def test_a_step_line_is_filled_in_and_limited_to_two_threads():
    words = ra.step_words("bodies\n--crate-name\n@NAME@\n--threads\n12\n--output\n@OUT@.rtb\n@EXTRA@\n@ROOT@\n",
                          "my_app", ["--spec", "x"])
    assert words == ["bodies", "--crate-name", "my_app", "--threads", "2", "--output", "/work/my_app.rtb",
                     "--spec", "x", "/app/src/main.rt"]


def _record(folder, module, *names):
    cache = folder / "my_app.theorem.cache"
    cache.mkdir(exist_ok=True)
    entries = [f"pub {n}".encode() for n in names]
    (cache / f"Rattle-my_app-{module}.oantt").write_bytes(b"\0" + b"".join(bytes([len(e)]) + e for e in entries))


def test_contracts_come_from_the_checkers_records(tmp_path):
    assert ra.contracts(str(tmp_path), "my_app") is None
    _record(tmp_path, "contracts", "main-ensures-as-written", "inner-deep-ensures-as-written", "inner-deep-ensures")
    assert ra.contracts(str(tmp_path), "my_app") is None
    _record(tmp_path, "crate-contracts", "peak-ensures-as-written", "plain-ensures", "q-requires-as-written",
            "crate-std-process-X-ensures-as-written", "ops-Drop-drop-ensures-as-written",
            "other-ensures-as-written-more")
    assert ra.contracts(str(tmp_path), "my_app") == ["inner-deep", "peak"]


def test_a_new_app_has_a_contract_and_never_replaces_a_folder(tmp_path):
    app = tmp_path / "my-app"
    ra.new(str(app))
    source = (app / "src" / "main.rt").read_text(encoding="utf-8")
    assert "fn percent" in source and "ensures" in source
    assert "@" not in source and (app / "proofs" / "Lib.antt").is_file()
    with pytest.raises(ra.BuildError):
        ra.new(str(app))
    with pytest.raises(ra.BuildError):
        ra.new(str(tmp_path / "Bad.Name"))
    assert not (tmp_path / "Bad.Name").exists()


def _prove(app):
    done = subprocess.run([sys.executable, os.path.join(REPO, "tools", "rattle_app.py"), "prove", str(app)],
                          capture_output=True, text=True, timeout=600)
    return done.returncode, done.stdout + done.stderr


prover = pytest.mark.skipif(not os.environ.get("NEXUSAI_TEST_RATTLE_PROVE"),
                            reason="needs Docker and the proof checker: make test-rattle-prove")


@prover
def test_prover_accepts_the_examples_and_a_new_app(tmp_path):
    code, text = _prove(PEAK)
    assert code == 0 and "the contracts of peak" in text and "not covered" in text, text
    code, text = _prove(os.path.join(REPO, "examples", "rattleapps", "tally"))
    assert code == 0 and "contracts of" not in text, text
    ra.new(str(tmp_path / "fresh"))
    code, text = _prove(tmp_path / "fresh")
    assert code == 0 and "the contracts of percent" in text, text


@prover
@pytest.mark.parametrize("path,old,new", [
    ("src/main.rt", "if x > best", "if x < best"),
    ("proofs/Lib.antt", "grind (below, known.loop-x.invariant)", "?"),
    ("proofs/Lib.antt", "→ v ≤ largest items\n", "→ v < largest items\n"),
], ids=["wrong-body", "hole", "false-lemma"])
def test_prover_refuses(tmp_path, path, old, new):
    app = tmp_path / "peak"
    shutil.copytree(PEAK, app)
    text = (app / path).read_text(encoding="utf-8")
    assert text.count(old) == 1
    (app / path).write_text(text.replace(old, new), encoding="utf-8")
    code, out = _prove(app)
    assert code != 0 and "NOT PROVED" in out and "source proofs checked" not in out, out


@prover
def test_prover_names_no_contract_that_it_did_not_check(tmp_path):
    app = tmp_path / "peak"
    shutil.copytree(PEAK, app)
    lie = "fn {}() -> u32\n    ensures lie {{ result ≡ 7 }}\n{{ 8 }}\n"
    (app / "src" / "unused.rt").write_text(lie.format("unused"), encoding="utf-8")
    with open(app / "src" / "main.rt", "a", encoding="utf-8") as fh:
        fh.write("/* outer /* nested */\n" + lie.format("commented") + "*/\n")
    code, text = _prove(app)
    assert code == 0 and "the contracts of peak\n" in text, text
