#!/usr/bin/env python3
"""Check the host prerequisites for NexusAI OS and driver development."""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


@dataclasses.dataclass(frozen=True)
class Check:
    name: str
    ok: bool
    required: bool
    detail: str
    remedy: str = ""

    def as_dict(self) -> dict:
        return dataclasses.asdict(self)


def native_command(command: list[str], platform: str | None = None) -> list[str]:
    parts = [str(part) for part in command]
    current_platform = platform or os.name
    if (
        current_platform == "nt"
        and Path(parts[0]).suffix.lower() in (".cmd", ".bat")
    ):
        return [os.environ.get("COMSPEC", "cmd.exe"), "/d", "/s", "/c", "call", *parts]
    return parts


def probe(command: list[str], cwd: Path = ROOT) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(
            native_command(command),
            cwd=cwd,
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None


def version_numbers(text: str) -> tuple[int, ...]:
    match = re.search(r"(\d+)\.(\d+)(?:\.(\d+))?", text)
    if not match:
        return ()
    return tuple(int(part or 0) for part in match.groups())


def executable_check(name: str, *, required: bool = True, remedy: str = "") -> Check:
    location = shutil.which(name)
    return Check(
        name,
        location is not None,
        required,
        location or "command not found on PATH",
        remedy,
    )


def code_executable() -> str | None:
    configured = os.environ.get("NEXUSAI_CODE_CMD")
    if configured:
        return configured
    for name in ("code", "code-insiders"):
        found = shutil.which(name)
        if found:
            return found
    home = Path.home()
    local_app_data = Path(
        os.environ.get("LOCALAPPDATA", str(home / "AppData" / "Local"))
    )
    candidates = [
        local_app_data / "Programs" / "Microsoft VS Code" / "bin" / "code.cmd",
        local_app_data / "Programs" / "Microsoft VS Code Insiders" / "bin" / "code-insiders.cmd",
        Path("/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"),
        Path("/Applications/Visual Studio Code - Insiders.app/Contents/Resources/app/bin/code"),
        Path("/usr/bin/code"),
        Path("/usr/local/bin/code"),
        Path("/snap/bin/code"),
        Path("/opt/visual-studio-code/bin/code"),
        Path("/usr/share/code/bin/code"),
    ]
    for variable in ("PROGRAMFILES", "PROGRAMFILES(X86)"):
        base = os.environ.get(variable)
        if base:
            candidates.append(Path(base) / "Microsoft VS Code" / "bin" / "code.cmd")
    for candidate in candidates:
        if candidate.is_file():
            return str(candidate)
    return None


def antigravity_executable() -> str | None:
    """Launcher of the Antigravity IDE, the editor that runs VS Code extensions.

    Not `agy` or Antigravity.app: those are the agent CLI and the agent app,
    and neither has an extension host.
    """
    configured = os.environ.get("NEXUSAI_ANTIGRAVITY_CMD")
    if configured:
        return configured
    for name in ("antigravity-ide", "agy-ide"):
        found = shutil.which(name)
        if found:
            return found
    home = Path.home()
    local_app_data = Path(
        os.environ.get("LOCALAPPDATA", str(home / "AppData" / "Local"))
    )
    bundle = Path("Antigravity IDE.app/Contents/Resources/app/bin/antigravity-ide")
    for candidate in (
        local_app_data / "Programs" / "Antigravity IDE" / "bin" / "antigravity-ide.cmd",
        Path("/Applications") / bundle,
        home / "Applications" / bundle,
    ):
        if candidate.is_file():
            return str(candidate)
    return None


def preferred_python(root: Path) -> str:
    for relative in ((".venv", "Scripts", "python.exe"), (".venv", "bin", "python3")):
        candidate = root.joinpath(*relative)
        if candidate.is_file():
            return str(candidate)
    return sys.executable


def check_requirements(
    root: Path = ROOT,
    *,
    needs_npm: bool = False,
    include_vscode: bool = True,
    require_make: bool = True,
) -> list[Check]:
    checks: list[Check] = []
    checks.append(
        Check(
            "Python 3.10+",
            sys.version_info >= (3, 10),
            True,
            sys.version.split()[0],
            "Install Python 3.10 or newer.",
        )
    )
    checks.append(
        executable_check(
            "make",
            required=require_make,
            remedy="GNU Make is required for OS builds, but not for editor/assistant installation.",
        )
    )
    for name, remedy in (
        ("git", "Install Git."),
        ("cargo", "Install the pinned Rust toolchain with rustup."),
        ("clang", "Install Clang with the AArch64 bare-metal target."),
        ("rust-lld", "Install llvm-tools-preview and add rust-lld to PATH."),
        ("ssh", "Install OpenSSH."),
        ("sftp", "Install OpenSSH with SFTP support."),
        ("qemu-system-aarch64", "Install QEMU for AArch64 (macOS: make deps-macos-install)."),
    ):
        checks.append(executable_check(name, remedy=remedy))

    node = shutil.which("node")
    node_version = probe([node, "--version"]) if node else None
    node_ok = bool(
        node_version
        and node_version.returncode == 0
        and version_numbers(node_version.stdout) >= (18, 0, 0)
    )
    checks.append(
        Check(
            "Node.js 18+",
            node_ok,
            True,
            node_version.stdout.strip() if node_version else "node not found",
            "Install Node.js 18 or newer for the shared nexusai-os CLI.",
        )
    )
    checks.append(
        executable_check(
            "npm",
            required=needs_npm,
            remedy="Install npm to build the missing VSIX, or provide --extension <path>.",
        )
    )

    toolchain_text = (root / "rust-toolchain.toml").read_text(encoding="utf-8")
    channel_match = re.search(r'^channel\s*=\s*"([^"]+)"', toolchain_text, re.MULTILINE)
    expected_rust = channel_match.group(1) if channel_match else ""
    rustc = shutil.which("rustc")
    rustc_version = probe([rustc, "--version"]) if rustc else None
    actual_rust = (
        version_numbers(rustc_version.stdout)
        if rustc_version and rustc_version.returncode == 0
        else ()
    )
    expected_numbers = version_numbers(expected_rust)
    rust_ok = bool(actual_rust and actual_rust == expected_numbers)
    checks.append(
        Check(
            f"Rust {expected_rust}",
            rust_ok,
            True,
            rustc_version.stdout.strip() if rustc_version else "rustc not found",
            f"Run rustup toolchain install {expected_rust} and use the repository override.",
        )
    )
    rustup = shutil.which("rustup")
    components = probe([rustup, "component", "list", "--installed"], root) if rustup else None
    required_components = ("clippy", "rustfmt", "rust-src", "llvm-tools")
    installed_components = components.stdout.splitlines() if components else []
    missing_components = [
        component
        for component in required_components
        if not any(
            installed == component or installed.startswith(component + "-")
            for installed in installed_components
        )
    ]
    checks.append(
        Check(
            "Rust components",
            components is not None and components.returncode == 0 and not missing_components,
            True,
            "missing: " + ", ".join(missing_components) if missing_components else "clippy, rustfmt, rust-src, llvm-tools-preview",
            f"rustup component add clippy rustfmt rust-src llvm-tools-preview --toolchain {expected_rust}",
        )
    )
    targets = probe([rustup, "target", "list", "--installed"], root) if rustup else None
    installed_targets = targets.stdout.splitlines() if targets else []
    required_targets = ("aarch64-unknown-none", "wasm32-wasip1")
    missing_targets = [target for target in required_targets if target not in installed_targets]
    checks.append(
        Check(
            "Rust targets",
            targets is not None and targets.returncode == 0 and not missing_targets,
            True,
            "missing: " + ", ".join(missing_targets) if missing_targets else ", ".join(required_targets),
            f"rustup target add aarch64-unknown-none wasm32-wasip1 --toolchain {expected_rust}",
        )
    )

    python = preferred_python(root)
    cryptography = probe([python, "-c", "import cryptography"], root)
    checks.append(
        Check(
            "Python cryptography",
            cryptography is not None and cryptography.returncode == 0,
            True,
            python,
            "Install cryptography in the repository .venv; nxdrv refuses to sign without it.",
        )
    )
    model_modules = probe(
        [python, "-c", "import numpy, safetensors, sentencepiece"], root
    )
    checks.append(
        Check(
            "LLM packer Python modules (optional)",
            model_modules is not None and model_modules.returncode == 0,
            False,
            "numpy, safetensors, sentencepiece",
            "Install these only when packing LLM models.",
        )
    )
    micropython = root / "third_party" / "micropython"
    micropython_ok = (micropython / "py").is_dir() and (micropython / "mpy-cross").is_dir()
    checks.append(
        Check(
            "Pinned MicroPython tree",
            micropython_ok,
            True,
            str(micropython),
            "Run bash scripts/fetch_micropython.sh before the default kernel build.",
        )
    )

    code = code_executable()
    code_version = probe([code, "--version"]) if code else None
    code_lines = code_version.stdout.splitlines() if code_version else []
    code_ok = bool(
        code_version
        and code_version.returncode == 0
        and version_numbers(code_version.stdout) >= (1, 96, 0)
    )
    checks.append(
        Check(
            "VS Code 1.96+ (editor installation)",
            code_ok,
            include_vscode and code is not None,
            code_lines[0] if code_lines else "VS Code launcher unavailable or did not report a version; assistant skills can still be installed",
            "Install or upgrade VS Code, or rerun with --skip-vscode.",
        )
    )
    antigravity = antigravity_executable()
    checks.append(
        Check(
            "Antigravity IDE (optional)",
            antigravity is not None,
            False,
            antigravity or "Antigravity IDE launcher not found; assistant skills can still be installed",
            "Install the Antigravity IDE to use the extension there; the Antigravity app and CLI need only the skills.",
        )
    )
    return checks


def report(checks: list[Check], *, json_output: bool = False) -> None:
    if json_output:
        print(json.dumps([check.as_dict() for check in checks], indent=2))
        return
    for check in checks:
        status = "ok" if check.ok else "missing" if check.required else "optional"
        print(f"[{status}] {check.name}: {check.detail}")
        if not check.ok and check.remedy:
            print(f"  fix: {check.remedy}")
    missing = [check for check in checks if check.required and not check.ok]
    optional = [check for check in checks if not check.required and not check.ok]
    print(
        f"Requirements: {len(checks) - len(missing) - len(optional)} available, "
        f"{len(missing)} required missing, {len(optional)} optional unavailable."
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--needs-npm", action="store_true", help="require npm because the VSIX must be built")
    parser.add_argument("--skip-vscode", action="store_true", help="do not require a compatible VS Code when present")
    parser.add_argument("--json", action="store_true", help="emit machine-readable results")
    args = parser.parse_args(argv)
    checks = check_requirements(
        args.root.resolve(), needs_npm=args.needs_npm, include_vscode=not args.skip_vscode
    )
    report(checks, json_output=args.json)
    return 1 if any(check.required and not check.ok for check in checks) else 0


if __name__ == "__main__":
    raise SystemExit(main())
