"""
Regression checks for NexusAI OS pip support wiring.

This keeps the CLI, MicroPython port, and embedded pip module aligned.
"""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLI_RS = ROOT / "src" / "kernel" / "cli.rs"
PYTHON_RS = ROOT / "src" / "kernel" / "python.rs"
MP_C = ROOT / "micropython_port" / "nexusai_mp.c"
GEN_HEADERS = ROOT / "micropython_port" / "gen_headers.py"
MP_MAKEFILE = ROOT / "micropython_port" / "Makefile"
PIP_PY = ROOT / "micropython_port" / "pip.py"
README = ROOT / "docs" / "REFERENCE.md"


def _read(path: Path) -> str:
    data = path.read_text(encoding="utf-8")
    assert data, f"empty file: {path}"
    return data


def _assert_contains(haystack: str, needle: str, label: str) -> None:
    assert needle in haystack, f"missing {label}: {needle}"


def main() -> None:
    cli_src = _read(CLI_RS)
    python_src = _read(PYTHON_RS)
    mp_src = _read(MP_C)
    gen_headers = _read(GEN_HEADERS)
    makefile = _read(MP_MAKEFILE)
    pip_py = _read(PIP_PY)
    readme = _read(README)

    _assert_contains(cli_src, "handle_pip_command(args, uart, state);", "top-level pip CLI dispatch")
    _assert_contains(cli_src, "trimmed.strip_prefix(\"pip \")", "python repl pip shorthand")
    _assert_contains(cli_src, 'if subcmd == b"-c"', "python -c support")
    _assert_contains(cli_src, 'if subcmd == b"-m"', "python -m support")
    _assert_contains(cli_src, 'handle_python_dash_m_pip_command', "python -m pip adapter")
    _assert_contains(cli_src, 'pip 0.1 (NexusAI OS MicroPython shim)', "python -m pip version output")
    _assert_contains(cli_src, 'source_spec.starts_with("https://")', "pip HTTPS source support")
    _assert_contains(cli_src, 'fetch_https_module_source', "pip HTTPS fetch helper")
    _assert_contains(cli_src, 'only https:// URLs are supported for network installs', "pip HTTPS validation")
    _assert_contains(cli_src, "pip install: installed", "pip install success path")

    _assert_contains(python_src, "pub unsafe extern \"C\" fn nexusai_fs_read_file", "filesystem read bridge")

    _assert_contains(mp_src, "#include \"pip_src.h\"", "embedded pip header include")
    _assert_contains(mp_src, "strcmp(base, \"pip\")", "pip import hook")
    _assert_contains(mp_src, 'const char *roots[] = { "", "/packages", "/lib" };', "filesystem import search roots")
    _assert_contains(mp_src, "nexusai_fs_read_file", "filesystem-backed source loader")

    _assert_contains(gen_headers, "('pip.py',        'pip_src')", "pip header generation")
    _assert_contains(makefile, "$(BUILD)/os_src.h $(BUILD)/nn_src.h $(BUILD)/pip_src.h", "pip build dependency")

    _assert_contains(pip_py, "def install(source, name=None):", "pip install function")
    _assert_contains(pip_py, 'if source.startswith("https://"):', "pip.py HTTPS delegation")
    _assert_contains(pip_py, '_os.shell("pip install {}".format(source))', "pip.py shell delegation")
    _assert_contains(pip_py, "def uninstall(name):", "pip uninstall function")
    _assert_contains(pip_py, "def show(name):", "pip show function")
    _assert_contains(pip_py, "def list():", "pip list function")

    _assert_contains(readme, "MicroPython `pip` compatibility layer", "README pip summary")
    _assert_contains(readme, "`pip install <path.py>` copies a local single-file module into `/packages/<name>.py`", "README pip install docs")
    _assert_contains(readme, "`pip install https://.../module.py` downloads a direct HTTPS single-file module into `/packages`", "README pip HTTPS docs")

    print("PASS: test_pip_support")


if __name__ == "__main__":
    main()
