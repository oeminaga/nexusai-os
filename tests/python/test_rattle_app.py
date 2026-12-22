"""Host tests of tools/rattle_app.py: no Docker, no network, no compiler.
The real build and run is `make test-rattle-app`."""
import importlib.util
import os
import re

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
