"""Regression checks for the host-side PyPI single-file export helper."""

from __future__ import annotations

import importlib.util
import io
import pathlib
import tarfile
import tempfile
import zipfile


ROOT = pathlib.Path(__file__).resolve().parents[2]
MODULE_PATH = ROOT / "tools" / "pypi_singlefile_export.py"


def _load_module():
    spec = importlib.util.spec_from_file_location("pypi_singlefile_export", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(module)
    return module


def _build_zip(entries: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in entries.items():
            archive.writestr(name, data)
    return buffer.getvalue()


def _build_targz(entries: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, data in entries.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def main() -> None:
    module = _load_module()

    zip_payload = _build_zip(
        {
            "six-1.0.0/six.py": b"VALUE = 6\n",
            "six-1.0.0/PKG-INFO": b"metadata\n",
            "six-1.0.0/tests/test_basic.py": b"assert True\n",
        }
    )
    members = module.iter_archive_members("six-1.0.0.zip", zip_payload)
    selected_path, selected_bytes = module.choose_python_member(members, "six")
    assert selected_path.endswith("six.py")
    assert selected_bytes == b"VALUE = 6\n"

    tar_payload = _build_targz(
        {
            "demo-1.0.0/demo.py": b"VALUE = 7\n",
            "demo-1.0.0/setup.py": b"from setuptools import setup\n",
        }
    )
    members = module.iter_archive_members("demo-1.0.0.tar.gz", tar_payload)
    selected_path, selected_bytes = module.choose_python_member(members, "demo")
    assert selected_path.endswith("demo.py")
    assert selected_bytes == b"VALUE = 7\n"

    conflict_payload = _build_zip(
        {
            "pkg-1.0.0/alpha.py": b"A = 1\n",
            "pkg-1.0.0/beta.py": b"B = 2\n",
        }
    )
    members = module.iter_archive_members("pkg-1.0.0.zip", conflict_payload)
    try:
        module.choose_python_member(members, None)
    except module.ExportError:
        pass
    else:
        raise AssertionError("expected ExportError for ambiguous archive")

    with tempfile.TemporaryDirectory() as tmpdir:
        out_dir = pathlib.Path(tmpdir)
        destination = out_dir / "six.py"
        destination.write_bytes(selected_bytes)
        assert destination.read_bytes() == b"VALUE = 7\n"

    print("PASS: test_pypi_singlefile_export")


if __name__ == "__main__":
    main()
