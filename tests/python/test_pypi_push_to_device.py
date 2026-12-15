"""Regression checks for the host-side DigiCyst upload/install helper."""

from __future__ import annotations

import importlib.util
import pathlib


ROOT = pathlib.Path(__file__).resolve().parents[2]
MODULE_PATH = ROOT / "tools" / "pypi_push_to_device.py"


def _load_module():
    spec = importlib.util.spec_from_file_location("pypi_push_to_device", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(module)
    return module


def main() -> None:
    module = _load_module()

    commands = module.build_upload_install_commands(
        edge_path="/six.py",
        data=b"VALUE = 6\n",
        chunk_bytes=4,
        module_name="six",
        install=True,
        cleanup_source=False,
    )
    assert commands[0] == "rm /six.py"
    assert commands[1].startswith("writehex /six.py ")
    assert any(cmd.startswith("appendhex /six.py ") for cmd in commands)
    assert "pip install /six.py" in commands
    assert "pip show six" in commands
    assert commands[-1] == "exit"

    nested = module.build_upload_install_commands(
        edge_path="/tmp/demo.py",
        data=b"A = 1\n",
        chunk_bytes=32,
        module_name="demo",
        install=False,
        cleanup_source=True,
    )
    assert nested[0] == "mkdir /tmp"
    assert nested[1] == "rm /tmp/demo.py"
    assert nested[-2] == "rm /tmp/demo.py"
    assert nested[-1] == "exit"

    print("PASS: test_pypi_push_to_device")


if __name__ == "__main__":
    main()
